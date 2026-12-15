//! World-only Monowire contact traces. IDs, never game object handles, survive a tick.
use super::{belt, cyberware, ent_spawn, reach};
use crate::script_call::Value;
use cvr_rig::monowire::heat::{self, Frame, Hit, Surface};
use cvr_rig::wire::{v3, Vec3};
use red4ext_abi::cname::CName;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Mutex,
};
use std::time::Instant;

const MAX_MARKS: usize = 10;
const PER_SWING: usize = 4;
const SCAN_MS: u128 = 32;
const STROKE_MS: u128 = 55;
const LOOKS: [&str; 5] = ["hot", "warm", "ember", "cool", "ash"];
struct Active {
    id: u64,
    point: Vec3,
    start: Instant,
    surface: Surface,
    level: usize,
    seen: bool,
    hidden: bool,
    next: Instant,
}
// One summary per swing only when motion recording is explicitly enabled.
#[derive(Default)]
struct Counts {
    scans: usize,
    probes: usize,
    hits: usize,
    skipped_materials: usize,
    unavailable: usize,
    errors: usize,
    by_preset: [usize; 4],
}

#[derive(Default)]
struct State {
    stats: Counts,
    session: u64,
    active: Vec<Active>,
    previous: Option<Frame>,
    swing: Option<u32>,
    count: usize,
    turn: usize,
    last: Option<Instant>,
    last_mark: Option<Instant>,
    failures: u32,
    preset: usize,
    short: bool,
    solver_hits: i32,
    calibration: Option<Instant>,
}
impl State {
    fn can_scan(&self, now: Instant) -> bool {
        self.count < PER_SWING
            && self.active.len() < MAX_MARKS
            && self.last.is_none_or(|t| now.duration_since(t).as_millis() >= SCAN_MS)
            && self.last_mark.is_none_or(|t| now.duration_since(t).as_millis() >= STROKE_MS)
    }

    fn report(&mut self) {
        let c = std::mem::take(&mut self.stats);
        if c.scans > 0 && cvr_rig::monowire::RECORDING.load(Ordering::Relaxed) {
            cvr_host::log!(
                "[WireHeat] swing={} scans={} probes={} hits={} filtered={} unavailable={} spawned={} errors={} by_preset={:?} solver_hits={}\n",
                self.swing.unwrap_or_default(), c.scans, c.probes, c.hits, c.skipped_materials, c.unavailable, self.count, c.errors, c.by_preset, self.solver_hits
            );
        }
    }
}

// Even if a synchronous engine callback detaches while tick owns STATE, the
// next session must not resolve or despawn IDs created in the previous one.
static SESSION: AtomicU64 = AtomicU64::new(0);
static STATE: Mutex<Option<State>> = Mutex::new(None);

fn xyz(p: Vec3) -> [f64; 3] {
    [p.x as f64, p.y as f64, p.z as f64]
}
fn fade(m: &mut Active, now: Instant, force: bool) -> bool {
    let age = now.duration_since(m.start).as_secs_f32();
    let level = if force { None } else { m.surface.level(age) };
    if !force && (m.next > now || (m.seen && Some(m.level) == level)) {
        return true;
    }
    m.next = now + std::time::Duration::from_millis(45);
    let Some(e) = reach::find_entity(m.id).ok().filter(|e| !e.is_null()) else {
        // A request can resolve asynchronously. Allow an expired request to
        // finish loading so that even a late arrival is removed.
        if age >= 5. && !m.seen {
            cvr_host::log!("[WireHeat] unresolved entity id={}\n", m.id);
        }
        return !force && age < 5.;
    };
    let comp = belt::h(
        &e,
        "FindComponentByName",
        &[Value::U64(CName::hashed("vrWireHeat").0)],
    );
    // Resolve ownership on every visit. Never despawn another object if an ID
    // has been recycled or the component has not finished loading.
    if comp.is_null() {
        return !force && !m.seen && age < 5.;
    }
    let Some(next) = level else {
        if !m.hidden {
            belt::toggle(&comp, false);
            m.hidden = true;
        }
        let removed = ent_spawn::despawn(&e);
        if !removed && age >= 5. {
            cvr_host::log!("[WireHeat] could not release hidden entity id={}\n", m.id);
        }
        return !removed && age < 5. && !force;
    };
    if !m.seen && cvr_rig::monowire::RECORDING.load(Ordering::Relaxed) {
        cvr_host::log!("[WireHeat] component ready after {:.0}ms\n", age * 1000.);
    }
    m.seen = true;
    if next != m.level
        && next < LOOKS.len()
        && crate::engine_objects::component_change_appearance(
            &comp,
            CName::hashed(LOOKS[next]).0,
            false,
        )
    {
        m.level = next;
    }
    true
}

pub(super) fn tick() {
    let Ok(mut guard) = STATE.try_lock() else {
        return;
    };
    let session = SESSION.load(Ordering::Acquire);
    let current = || session == SESSION.load(Ordering::Acquire);
    let now = Instant::now();
    if guard.as_ref().is_some_and(|s| s.session != session) {
        *guard = None;
    }
    if let Some(s) = guard.as_mut() {
        s.active.retain_mut(|m| current() && fade(m, now, false));
        if s.stats.scans != 0 && s.last.is_some_and(|t| t.elapsed().as_millis() > 260) {
            s.report();
        }
    }
    let Some(frame) = heat::take() else {
        return;
    };
    if !current() || !heat::ENABLED.load(Ordering::Acquire) || frame.time.elapsed().as_millis() > 85
    {
        return;
    }
    let s = guard.get_or_insert_with(|| State {
        session,
        ..State::default()
    });
    if s.swing != Some(frame.swing) {
        s.report();
        s.swing = Some(frame.swing);
        s.previous = None;
        s.count = 0;
        s.last = None;
    }
    if !s.can_scan(now) {
        return;
    }
    s.last = Some(now);
    let sq = super::game_system("GetSpatialQueriesSystem");
    s.stats.scans += 1;
    if sq.is_null() || !ent_spawn::available() {
        s.stats.unavailable += 1;
        return;
    }
    let mut recent = [Vec3::default(); MAX_MARKS];
    for (out, m) in recent.iter_mut().zip(&s.active) {
        *out = m.point;
    }
    let mut material = 0;
    let mut kind = None;
    // First calibrate against the floor below the hand, without emitting
    // anything. Separate engine call failures from a legitimate empty result.
    let mut budget = heat::BUDGET;
    if s.calibration.is_none()
        || (s.stats.hits == 0 && s.calibration.is_some_and(|t| t.elapsed().as_secs() >= 5))
    {
        s.calibration = Some(now);
        let a = frame.arms[0][5] + v3(0., 0., 0.25);
        let b = a - v3(0., 0., 3.5);
        let mut answer = [0i8; 4];
        for short in [false, true] {
            for (i, result) in answer.iter_mut().enumerate() {
                budget -= 1;
                *result = match cyberware::heat_trace(&sq, xyz(a), xyz(b), i, short) {
                    Ok(Some(_)) => 1,
                    Ok(None) => 0,
                    Err(()) => -1,
                };
            }
            if let Some(i) = [2, 1, 0, 3].into_iter().find(|&i| answer[i] == 1) {
                s.preset = i;
                s.short = short;
                break;
            }
        }
        if cvr_rig::monowire::RECORDING.load(Ordering::Relaxed) {
            cvr_host::log!(
                "[WireHeat] floor Bullet/Camera/Sight/Melee={answer:?} primary={} short={}\n",
                cyberware::PRESETS[s.preset],
                s.short
            );
        }
    }
    if let Some((i, total)) = cyberware::last_wire_surface() {
        if total != s.solver_hits {
            s.solver_hits = total;
            s.preset = i;
            s.short = false;
        }
    }
    let prior_hits = s.stats.hits;
    let mut calls = 0;
    let (mark, _) = heat::scan(
        &frame,
        s.previous.as_ref(),
        s.turn,
        &recent[..s.active.len()],
        |a, b| {
            if !current() {
                return None;
            }
            if calls >= budget {
                return None;
            }
            calls += 1;
            let (t, name) = match cyberware::heat_trace(&sq, xyz(a), xyz(b), s.preset, s.short) {
                Ok(hit) => hit?,
                Err(()) => {
                    s.stats.errors += 1;
                    return None;
                }
            };
            s.stats.hits += 1;
            s.stats.by_preset[s.preset] += 1;
            if name != material || kind.is_none() {
                material = name;
                kind = if name == 0 {
                    Some(Surface::Solid)
                } else {
                    Surface::from_material(&CName(name).text().to_string())
                };
            }
            if kind.is_none() {
                s.stats.skipped_materials += 1;
            }
            Some(Hit {
                point: v3(t[0], t[1], t[2]),
                normal: v3(t[3], t[4], t[5]),
                surface: kind?,
            })
        },
    );
    let probes = calls;
    s.stats.probes += probes;
    if s.stats.hits == prior_hits {
        s.preset = (s.preset + 1) % cyberware::PRESETS.len();
    }
    s.turn ^= 1;
    s.previous = Some(frame);
    let Some(mark) = mark else { return };
    let x = mark.along;
    let z = mark.normal;
    let y = v3(
        z.y * x.z - z.z * x.y,
        z.z * x.x - z.x * x.z,
        z.x * x.y - z.y * x.x,
    );
    let q = reach::quat_from_basis(xyz(x), xyz(y), xyz(z));
    let template = match (mark.surface, mark.long) {
        (Surface::Metal, false) => r"vrport\fx\vr_wire_metal.ent",
        (Surface::Solid, false) => r"vrport\fx\vr_wire_stone.ent",
        (Surface::Metal, true) => r"vrport\fx\vr_wire_metal_long.ent",
        (Surface::Solid, true) => r"vrport\fx\vr_wire_stone_long.ent",
    };
    // Just clear the tested patch, without a view-facing quad or a moving parent.
    let p = xyz(mark.point + mark.normal * 0.0026);
    if !current() || !q.iter().all(|v| v.is_finite()) {
        return;
    }
    s.last_mark = Some(now);
    let Some(id) = ent_spawn::spawn(template, p, q, 0) else {
        s.failures = s.failures.saturating_add(1);
        if s.failures <= 4 {
            cvr_host::log!("[WireHeat] spawn failed for {}\n", template);
        }
        return;
    };
    s.count += 1;
    if cvr_rig::monowire::RECORDING.load(Ordering::Relaxed) {
        cvr_host::log!(
            "[WireHeat] swing={} {:?} mark={} length_mm={:.0} probes={}\n",
            frame.swing,
            mark.surface,
            s.count,
            mark.length_m() * 1000.,
            probes
        );
    }
    s.active.push(Active {
        id,
        point: mark.point,
        start: now,
        surface: mark.surface,
        level: mark.surface.level(0.).unwrap_or(0),
        seen: false,
        hidden: false,
        next: now,
    });
}

// Drop IDs at the session boundary. Never ask a new world to resolve old IDs.
pub(super) fn detach() {
    heat::ENABLED.store(false, Ordering::Release);
    SESSION.fetch_add(1, Ordering::AcqRel);
    if let Ok(mut g) = STATE.try_lock() {
        *g = None;
    }
    let _ = heat::take();
}
pub(super) fn shutdown() {
    let old = STATE.try_lock().ok().and_then(|mut s| s.take());
    if let Some(mut s) = old.filter(|s| s.session == SESSION.load(Ordering::Acquire)) {
        for m in &mut s.active {
            fade(m, Instant::now(), true);
        }
    }
    detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn four_marks_fit_one_outbound_sweep_and_respect_the_scene_limit() {
        let start = Instant::now();
        let mut s = State::default();
        for t in [0, 60, 120, 180] {
            let at = start + Duration::from_millis(t);
            assert!(s.can_scan(at));
            s.last = Some(at);
            s.last_mark = Some(at);
            s.count += 1;
            assert!(!s.can_scan(at + Duration::from_millis(54)));
        }
        let next = start + Duration::from_millis(260);
        assert!(!s.can_scan(next));
        s.count = 0;
        assert!(s.can_scan(next));
        s.last = Some(next);
        assert!(!s.can_scan(next + Duration::from_millis(31)));
        for id in 1..=MAX_MARKS {
            s.active.push(Active {
                id: id as u64,
                point: Vec3::default(),
                start,
                surface: Surface::Solid,
                level: 1,
                seen: false,
                hidden: false,
                next,
            });
        }
        assert!(!s.can_scan(next + Duration::from_millis(100)));
        s.active.pop();
        assert!(s.can_scan(next + Duration::from_millis(100)));
    }
}
