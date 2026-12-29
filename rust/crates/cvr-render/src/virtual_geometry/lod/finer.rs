//! Of the engine's own levels of a mesh a finer one, where the one it picks by distance is off by more than the eye allows.
//!
//! A tree over a level that has lost its details cannot give them back. So where the engine draws a coarser level of a rigid
//! mesh, and that level is somewhere farther from the finest one than so many pixels on either eye's picture
//! (vg_lod_chain.h `cvr_vg_lod_errors`, lens.rs), the engine is told to draw another: the coarsest that is not, or else the
//! finest. (Not the finest at once: the game's meshes are lean, and a tree over 6600 triangles still draws 6200 of them
//! where the engine has 490.) It fades from one to the other as it always does. Nothing is changed for any other object: not
//! the engine's distances, not what it draws.
//!
//! Only when all of it can be drawn so: every large chunk of that level has its tree in the pool, its materials move nothing,
//! and what is drawn whole (small chunks) is not many times what the engine would draw. Until then, and whenever anything is
//! not known, the level is the engine's. And only so many triangles more than the engine's a frame: when there would be more,
//! more pixels are allowed, the same for all, so that those that are farthest off come first.

use super::*;
use std::collections::HashMap;
use std::sync::Mutex;

/// Hundredths of a pixel an engine's level may be off by before a finer one takes its place; 0: whatever it is.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometrySourcePx: AtomicU32 = AtomicU32::new(100);
/// Triangles all of them together may have more than what the engine would draw, in a frame (as the levels have them: what
/// the trees leave out of them is not known here).
#[no_mangle]
pub static CyberpunkVR_VirtualGeometrySourceTriangles: AtomicU32 = AtomicU32::new(300_000);
/// While GroupTime is on (the gathers' threads have no counter in common otherwise): proxies with a coarser level, of these those that are off by more than is allowed; a finer one given
/// instead; the engine's kept for want of: what is known of the mesh, the trees, materials that move nothing, few enough
/// triangles in small chunks, this frame's room for new ones. Meshes measured, those without a finer level. The last one
/// that was given another: its mesh, the engine's level (and 256 times the one given), how far that is off and what was
/// allowed, in micrometres. Triangles more than the engine's; how many times the pixels asked for are allowed now, in
/// thousandths, and in how many frames it was more than once. Of those given, the finest ones. The engine's kept for the
/// proxy's instances: too many, in cells, or none that is known.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryFiner: [AtomicU64; 24] = [const { AtomicU64::new(0) }; 24];
const F_ASKED: usize = 0;
const F_OFF: usize = 1;
const F_GIVEN: usize = 2;
const F_UNKNOWN: usize = 3;
const F_TREES: usize = 4;
const F_MATERIAL: usize = 5;
const F_WHOLE: usize = 6;
const F_BUDGET: usize = 7;
const F_MESHES: usize = 8;
const F_SINGLE: usize = 9;
const F_LAST: usize = 10;
const F_MORE: usize = 14;
const F_PRESSURE: usize = 15;
const F_PRESSED: usize = 16;
const F_FINEST: usize = 17;
const F_INSTANCES: usize = 18;
fn add(what: usize, n: u64) {
    CyberpunkVR_VirtualGeometryFiner[what].fetch_add(n, Relaxed);
}
#[inline]
fn tally(what: usize, n: u64) {
    if super::super::groups::timing() {
        add(what, n);
    }
}

/// Of the mesh's radius: more than this is not told apart (cvr_vg_lod_errors).
const MOST: f32 = 0.05;
/// A finer one stays until a coarser one is off by no more than this part of what is allowed.
const BACK: f32 = 0.75;
/// Triangles of meshes that change to a finer level in one frame: until their pages are read they are drawn whole.
const NEW_A_FRAME: u32 = 60_000;
/// Triangles that may be drawn whole, beside twice the engine's own.
const WHOLE: u32 = 2_000;
/// Instances of a proxy, at most: every one of them is looked at.
const INSTANCES: u32 = 32;

/// What is known of a mesh as long as it is where it is: its chunks' count and where their bindings are.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Errors {
    pub count: u32,
    pub bindings: usize,
    /// The finest level, and how far the others are from it; below 0: not known.
    pub finest: u8,
    pub errors: [f32; 8],
    /// Of each level; 0: the mesh has none such.
    pub triangles: [u32; 8],
}
static KNOWN: Mutex<Option<HashMap<usize, Errors>>> = Mutex::new(None);
/// The builder measured a mesh.
pub fn publish(mesh: usize, e: Errors) {
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let known = known.get_or_insert_with(HashMap::new);
    if known.len() > 1 << 15 {
        known.clear(); // (of meshes that are gone, most of them)
    }
    let new = known.insert(mesh, e) != Some(e);
    // (what is found without the lock may be of a mesh that was in the same place)
    let row = Row::of(mesh);
    if row.mesh.load(Relaxed) == mesh {
        row.put(mesh, &e);
    }
    if new {
        add(F_MESHES, 1);
        add(F_SINGLE, u64::from(!e.errors.iter().any(|e| *e != 0.0)));
    }
}
/// Whether the builder still has to measure it.
pub fn missing(mesh: usize, count: u32, bindings: usize) -> bool {
    KNOWN.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|k| k.get(&mesh)).is_none_or(|e| (e.count, e.bindings) != (count, bindings))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
enum Why {
    Ready = 1,
    Trees = 2,
    Material = 3,
    Whole = 4,
}
/// A mesh of `KNOWN` where it is found without a lock.
#[repr(align(64))]
struct Row {
    /// Odd while it is written.
    turn: AtomicU32,
    count: AtomicU32,
    mesh: AtomicUsize,
    bindings: AtomicUsize,
    finest: AtomicU32,
    errors: [AtomicU32; 8],
    triangles: [AtomicU32; 8],
    /// The frame a level's mesh trees were last looked at in (32 bits), and below it:
    /// `STATE_TREES` (waiting), `STATE_MATERIAL` (non-rigid factory), or the `whole` triangle count.
    state: [AtomicU64; 8],
}
const STATE_TREES: u32 = u32::MAX;
const STATE_MATERIAL: u32 = u32::MAX - 1;
const ROWS: usize = 4096;
static MESHES: [Row; ROWS] = [const { Row { turn: AtomicU32::new(0), count: AtomicU32::new(0), mesh: AtomicUsize::new(0), bindings: AtomicUsize::new(0), finest: AtomicU32::new(0), errors: [const { AtomicU32::new(0) }; 8], triangles: [const { AtomicU32::new(0) }; 8], state: [const { AtomicU64::new(0) }; 8] } }; ROWS];
impl Row {
    fn of(mesh: usize) -> &'static Row {
        &MESHES[(mesh as u64 >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) as usize >> 52]
    }
    fn get(&self, mesh: usize, count: u32, bindings: usize) -> Option<(u32, Errors)> {
        let turn = self.turn.load(Acquire);
        if turn & 1 != 0 || self.mesh.load(Relaxed) != mesh || self.count.load(Relaxed) != count || self.bindings.load(Relaxed) != bindings {
            return None;
        }
        let e = Errors { count, bindings, finest: self.finest.load(Relaxed) as u8, errors: core::array::from_fn(|i| f32::from_bits(self.errors[i].load(Relaxed))), triangles: core::array::from_fn(|i| self.triangles[i].load(Relaxed)) };
        core::sync::atomic::fence(Acquire);
        (self.turn.load(Relaxed) == turn).then_some((turn, e))
    }
    fn put(&self, mesh: usize, e: &Errors) -> Option<u32> {
        let turn = self.turn.load(Relaxed);
        if turn & 1 != 0 || self.turn.compare_exchange(turn, turn + 1, Acquire, Relaxed).is_err() {
            return None; // (another thread has one for it)
        }
        core::sync::atomic::fence(Release);
        self.mesh.store(mesh, Relaxed);
        self.count.store(e.count, Relaxed);
        self.bindings.store(e.bindings, Relaxed);
        self.finest.store(e.finest.into(), Relaxed);
        self.errors.iter().zip(e.errors).for_each(|(to, e)| to.store(e.to_bits(), Relaxed));
        self.triangles.iter().zip(e.triangles).for_each(|(to, n)| to.store(n, Relaxed));
        self.state.iter().for_each(|s| s.store(0, Relaxed));
        let next = turn.wrapping_add(2);
        self.turn.store(next, Release);
        Some(next)
    }
}
/// Meshes asked for at a time: every one is read back from the GPU.
static ASKED: [AtomicU64; 256] = [const { AtomicU64::new(0) }; 256];

/// A mesh and where all of it is.
#[derive(Clone, Copy, Debug)]
struct Body {
    /// Its box in the world, metres; the most its transform stretches it.
    bounds: [f32; 6],
    scale: f32,
}
/// The metres any of it may be off by, for so many times the pixels the frame's levels are allowed; None: none of it is ahead.
fn allowed(b: &Body, lens: &Lens, eye: &[i32; 3], times: f32) -> Option<f32> {
    let half: [f32; 3] = core::array::from_fn(|a| 0.5 * (b.bounds[a + 3] - b.bounds[a]));
    let to: [f32; 3] = core::array::from_fn(|a| (0.5 * (f64::from(b.bounds[a]) + f64::from(b.bounds[a + 3])) - f64::from(eye[a]) / UNITS) as f32);
    let reach = |u: &[f32; 3]| (0..3).map(|a| u[a].abs() * half[a]).sum::<f32>();
    if !(dot(&lens.axes[2], &to) + reach(&lens.axes[2]) > 0.0) {
        return None;
    }
    let lens = Lens { per_metre: lens.per_metre * times, ..*lens };
    Some(lens.allowed(&lens.extent(&to, dot(&half, &half).sqrt(), reach), 0.0))
}

/// What was said of a proxy the last time: it is said again for some frames, for little of it changes from one to the next.
struct Said {
    /// The proxy, and below it (4 bits each) the engine's level and the one given.
    who: AtomicU64,
    /// The frame (32 bits), and the triangles it has more than the engine's.
    when: AtomicU64,
}
/// Four that have the same place are in one line: one alone for each would be somebody else's for a third of a scene's 2800.
#[repr(align(64))]
struct Line([Said; 4]);
const SAID: usize = 2048;
static LAST: [Line; SAID] = [const { Line([const { Said { who: AtomicU64::new(0), when: AtomicU64::new(0) } }; 4]) }; SAID];
/// Frames it is said again for: so many, and up to three more, by the proxy, that they are not all asked anew in one frame.
const AGAIN: u32 = 6;
/// Frames after which a place among those that change their level is not kept any more.
const KEPT: u32 = 64;
impl Said {
    /// The place of this proxy, or the one that was said the longest ago.
    fn of(proxy: usize, now: u32) -> (&'static Said, u32) {
        let h = (proxy as u64 >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let line = &LAST[(h >> 53) as usize].0;
        let mine = line.iter().find(|s| s.who.load(Relaxed) >> 8 == proxy as u64);
        let place = mine.or_else(|| line.iter().max_by_key(|s| now.wrapping_sub((s.when.load(Relaxed) >> 32) as u32))).unwrap_or(&line[0]);
        (place, AGAIN + (h >> 40 & 3) as u32)
    }
    /// The level given for this one of the engine's, the frame, the triangles.
    fn get(&self, proxy: usize, level: i8) -> Option<(i8, u32, u32)> {
        let who = self.who.load(Acquire);
        let when = self.when.load(Relaxed);
        (who >> 4 == (proxy as u64) << 4 | level as u64).then_some(((who & 15) as i8, (when >> 32) as u32, when as u32))
    }
    /// (Two threads that say different things leave one or the other, or a frame long ago: it is asked again.)
    fn put(&self, proxy: usize, level: i8, given: i8, frame: u32, more: u32) {
        self.when.store(u64::from(frame) << 32 | u64::from(more), Relaxed);
        self.who.store((proxy as u64) << 8 | (level as u64) << 4 | given as u64, Release);
    }
}
/// The level a proxy is drawn at, for the engine's own choice `level`.
///
/// # Safety
/// `proxy` is a mesh proxy of the engine's whose level this thread is choosing.
pub unsafe fn choose(proxy: usize, level: i8) -> i8 {
    let limit = CyberpunkVR_VirtualGeometrySourcePx.load(Relaxed) as f32;
    let px = super::super::CyberpunkVR_VirtualGeometryErrorPx.load(Relaxed) as f32;
    let s = snapshot();
    if limit == 0.0 || px == 0.0 || s.enabled != 2 || s.lens == Lens::NONE || !(1..8).contains(&level) {
        return level;
    }
    let now = s.frame as u32;
    let (said, frames) = Said::of(proxy, now);
    let last = said.get(proxy, level);
    if let Some((given, _, more)) = last.filter(|l| now.wrapping_sub(l.1) < frames && !super::super::groups::timing()) {
        if more != 0 {
            pressure(s.frame);
            SPENT.0.fetch_add(more.into(), Relaxed);
        }
        return given;
    }
    let held = last.filter(|l| l.0 < level && now.wrapping_sub(l.1) <= KEPT).map(|l| l.0);
    match chosen(proxy, level, &s, limit / px, held) {
        Some((given, more)) => {
            said.put(proxy, level, given, now, more);
            given
        }
        // (not yet: asked again in the next frame)
        None => level,
    }
}
/// The level, and the triangles it has more than the engine's; None: another one would be right, and cannot be given yet.
/// `held`: the one that was given the last time, which has its place among those that change.
unsafe fn chosen(proxy: usize, level: i8, s: &Snapshot, times: f32, held: Option<i8>) -> Option<(i8, u32)> {
    let stays = Some((level, 0));
    let read = |at: usize| core::ptr::read_unaligned((proxy + at) as *const usize);
    let mesh = read(216);
    if mesh == 0 {
        return stays;
    }
    tally(F_ASKED, 1);
    let Some(scale) = stretched(proxy) else {
        tally(F_INSTANCES, 1);
        return stays;
    };
    let (count, bindings) = engine::mesh(mesh);
    if count == 0 || bindings < 0x10000 {
        return stays;
    }
    let body = Body { bounds: core::ptr::read_unaligned((proxy + 80) as *const [f32; 6]), scale };
    if !body.bounds.iter().all(|v| v.is_finite()) || !(0..3).all(|a| body.bounds[a] <= body.bounds[a + 3]) {
        return stays;
    }
    let Some(allowed) = allowed(&body, &s.lens, &s.eye, times * pressure(s.frame)) else { return stays };
    let row = Row::of(mesh);
    let known = row.get(mesh, count, bindings).map(|(t, e)| (Some(t), e)).or_else(|| {
        let known = KNOWN.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&mesh).copied().filter(|e| (e.count, e.bindings) == (count, bindings))?;
        let turn = row.put(mesh, &known);
        Some((turn, known))
    });
    let Some((row_turn, e)) = known else {
        // the most it can be off by is not too much: nobody needs to know
        let half: [f32; 3] = core::array::from_fn(|a| 0.5 * (body.bounds[a + 3] - body.bounds[a]));
        if dot(&half, &half).sqrt() * MOST > allowed {
            tally(F_UNKNOWN, 1);
            // (one frame in sixteen for each of 256: a place is another mesh's in a moment)
            let place = &ASKED[(mesh >> 6) % ASKED.len()];
            let last = place.load(Relaxed);
            if s.frame >= last + 16 && place.compare_exchange(last, s.frame, Relaxed, Relaxed).is_ok() {
                look(mesh, count, None, s.frame);
            }
        }
        return stays;
    };
    let off = e.errors[level as usize] * body.scale;
    if e.finest >= level as u8 || !(off > 0.0) {
        return stays;
    }
    let shown = core::ptr::read_unaligned((proxy + 468) as *const i8);
    let fits = |l: u8| {
        let off = e.errors[usize::from(l)] * body.scale;
        off >= 0.0 && off <= allowed * if shown >= 0 && l as i8 > shown { BACK } else { 1.0 }
    };
    if fits(level as u8) {
        return stays;
    }
    tally(F_OFF, 1);
    let best = (e.finest + 1..level as u8).rev().find(|&l| e.triangles[usize::from(l)] != 0 && fits(l)).unwrap_or(e.finest);
    let theirs = e.triangles[level as usize];
    // (what is shown stays until the one that is to follow it is there)
    let mut why = state(row, row_turn, proxy, mesh, count, best, theirs, s.frame);
    let mut given = best;
    if why != Why::Ready as u32 && shown >= e.finest as i8 && (shown as u8) < best && state(row, row_turn, proxy, mesh, count, shown as u8, theirs, s.frame) == Why::Ready as u32 {
        (why, given) = (Why::Ready as u32, shown as u8);
    }
    if why != Why::Ready as u32 {
        tally(match why { 3 => F_MATERIAL, 4 => F_WHOLE, _ => F_TREES }, 1);
        return if why == Why::Trees as u32 { None } else { stays };
    }
    let triangles = e.triangles[usize::from(given)];
    // (one that began to change goes on with it: the engine needs some frames for that)
    if given as i8 != shown && held != Some(given as i8) && !room(s.frame, triangles) {
        tally(F_BUDGET, 1);
        return None;
    }
    let more = triangles.saturating_sub(e.triangles[level as usize]);
    SPENT.0.fetch_add(more.into(), Relaxed);
    tally(F_MORE, more.into());
    tally(F_GIVEN, 1);
    tally(F_FINEST, u64::from(given == e.finest));
    if !super::super::groups::timing() {
        return Some((given as i8, more));
    }
    for (to, n) in CyberpunkVR_VirtualGeometryFiner[F_LAST..].iter().zip([mesh as u64, level as u64 | u64::from(given) << 8, (off * 1e6) as u64, (allowed * 1e6) as u64]) {
        to.store(n, Relaxed);
    }
    Some((given as i8, more))
}
/// The most any of a proxy's instances stretches the mesh.
///
/// One without instances has its transform at + 24 (sub_1434682C0: three rows, scaled, as an instance is; sub_14344ABE0 copies
/// it into the frame's table). One that was given instances (sub_14344F300) has only the middle of its box there, and a scale
/// of 1: theirs are in the array at + 264, or among the persistent ones from + 276 on, + 272 of them. Those in cells (0x2000
/// at + 234) are chosen for one by one (sub_143474AE0), which one box for all of them says nothing of.
unsafe fn stretched(proxy: usize) -> Option<f32> {
    let u = |at: usize| core::ptr::read_unaligned((proxy + at) as *const u32);
    let (array, n, index) = (core::ptr::read_unaligned((proxy + 264) as *const usize), u(272), u(276));
    let mut most = 0.0f32;
    let check = |w: [u32; 12], most: &mut f32| -> bool {
        let f = |k: usize| f32::from_bits(w[k]);
        let one = stretch(&core::array::from_fn(|c| [f(c), f(4 + c), f(8 + c)]));
        if !(one > 1e-6 && one < 1e6) {
            return false;
        }
        *most = (*most).max(one);
        true
    };
    if array == 0 && index == u32::MAX {
        let w: [u32; 12] = core::ptr::read_unaligned((proxy + 24) as *const [u32; 12]);
        return check(w, &mut most).then_some(most);
    }
    if n == 0 || n > INSTANCES || u(232) >> 16 & 0x2000 != 0 {
        return None;
    }
    if index != u32::MAX {
        let word = u64::from(index) << 33;
        for i in 0..n {
            if !check(engine::persistent_words_of(word, i)?, &mut most) {
                return None;
            }
        }
        return Some(most);
    }
    let first = array as *const u8;
    for i in 0..n as usize {
        let w: [u32; 12] = core::ptr::read_unaligned(first.add(48 * i).cast::<[u32; 12]>());
        if !check(w, &mut most) {
            return None;
        }
    }
    Some(most)
}
/// Evaluates mesh-intrinsic tree readiness (cached in `row.state` only while `row.turn == row_turn`)
/// plus proxy-specific material/triangle checks (`still`, `whole <= WHOLE + 2 * theirs`).
#[allow(clippy::too_many_arguments)]
unsafe fn state(row: &Row, row_turn: Option<u32>, proxy: usize, mesh: usize, count: u32, own: u8, theirs: u32, frame: u64) -> u32 {
    let evaluate = |raw: u32| -> u32 {
        match raw {
            STATE_TREES => Why::Trees as u32,
            STATE_MATERIAL => Why::Material as u32,
            whole if whole > WHOLE + 2 * theirs => Why::Whole as u32,
            _ if !still(proxy, own) => Why::Material as u32,
            _ => Why::Ready as u32,
        }
    };
    let Some(turn) = row_turn.filter(|&t| row.turn.load(Acquire) == t) else {
        return evaluate(look(mesh, count, Some(own), frame));
    };
    let place = &row.state[usize::from(own)];
    let cached = place.load(Acquire);
    core::sync::atomic::fence(Acquire);
    if row.turn.load(Relaxed) != turn {
        return evaluate(look(mesh, count, Some(own), frame));
    }
    let val = cached as u32;
    let again = if val < STATE_MATERIAL { 64 } else { 8 };
    if cached != 0 && (frame as u32).wrapping_sub((cached >> 32) as u32) < again {
        return evaluate(val);
    }
    // (by one thread, the others go by what was found last)
    let pending = if cached != 0 { val } else { STATE_TREES };
    if row.turn.load(Acquire) != turn || place.compare_exchange(cached, frame << 32 | u64::from(pending), AcqRel, Relaxed).is_err() {
        return evaluate(pending);
    }
    let found = look(mesh, count, Some(own), frame);
    if row.turn.load(Acquire) == turn {
        let _ = place.compare_exchange(frame << 32 | u64::from(pending), frame << 32 | u64::from(found), Release, Relaxed);
    }
    evaluate(found)
}
/// A frame (32 bits) and the triangles more than the engine's that were given in it.
static SPENT: Apart<AtomicU64> = Apart(AtomicU64::new(0));
/// (What all threads write is in a line of its own.)
#[repr(align(64))]
struct Apart<T>(T);
/// How many times the pixels asked for are allowed in this frame: more when the one before was over what it may have.
fn pressure(frame: u64) -> f32 {
    static NOW: Apart<AtomicU32> = Apart(AtomicU32::new(1.0f32.to_bits()));
    let was = SPENT.0.load(Relaxed);
    if was >> 32 != frame & 0xFFFF_FFFF && SPENT.0.compare_exchange(was, frame << 32, Relaxed, Relaxed).is_ok() {
        let now = pressed(f32::from_bits(NOW.0.load(Relaxed)), was as u32, CyberpunkVR_VirtualGeometrySourceTriangles.load(Relaxed));
        NOW.0.store(now.to_bits(), Relaxed);
        CyberpunkVR_VirtualGeometryFiner[F_PRESSURE].store((now * 1000.0) as u64, Relaxed);
        add(F_PRESSED, u64::from(now > 1.0));
    }
    f32::from_bits(NOW.0.load(Relaxed))
}
/// Up at once, down slowly, and neither when it is about right.
fn pressed(now: f32, spent: u32, most: u32) -> f32 {
    match () {
        _ if spent > most => (now * 1.25).min(64.0),
        _ if spent < most / 4 * 3 => (now / 1.02).max(1.0),
        _ => now,
    }
}
/// Whether a mesh of so many triangles may change its level in this frame: few enough change with it, and the pages of those
/// before it have come.
fn room(frame: u64, triangles: u32) -> bool {
    use super::super::pages;
    /// The frame (32 bits) and its triangles.
    static NEW: AtomicU64 = AtomicU64::new(0);
    let of = |what: usize| pages::CyberpunkVR_VirtualGeometryPages[what].load(Relaxed);
    if of(pages::N_WAITING) * 4 > of(pages::N_POOL) {
        return false;
    }
    let mine = |n: u64| if n >> 32 == frame & 0xFFFF_FFFF { n as u32 } else { 0 };
    NEW.fetch_update(Relaxed, Relaxed, |n| {
        let sum = mine(n).saturating_add(triangles);
        // (one that is larger than that by itself comes alone)
        (mine(n) == 0 || sum <= NEW_A_FRAME).then_some((frame & 0xFFFF_FFFF) << 32 | u64::from(sum))
    })
    .is_ok()
}
/// Whether a level of the mesh has ready trees, returning `STATE_TREES` / `STATE_MATERIAL` or the `whole` triangle count.
/// `own` None: nothing is known of the mesh yet, one of its trees is asked for, and the builder measures it with that.
unsafe fn look(mesh: usize, count: u32, own: Option<u8>, frame: u64) -> u32 {
    let least = super::super::groups::CyberpunkVR_VirtualGeometryGroupTreeLeast.load(Relaxed).saturating_mul(3);
    let mut chunks = Vec::with_capacity(count.min(1024) as usize);
    for sub in 0..count.min(1024) as u16 {
        let Some(c) = engine::of_mesh(mesh, sub) else { return STATE_TREES };
        chunks.push((sub, engine::lod_mask(mesh, sub), c));
    }
    let mask = chunks.iter().fold(0, |m, c| m | c.1);
    if mask == 0 {
        return STATE_TREES;
    }
    let lowest = mask.trailing_zeros() as u8;
    let unknown = own.is_none();
    let own = own.unwrap_or(lowest);
    let (mut whole, mut waiting) = (0u32, false);
    if chunks.iter().any(|c| c.1 >> own & 1 != 0 && engine::factory(mesh, c.0) != engine::RIGID) {
        return STATE_MATERIAL;
    }
    let largest = chunks.iter().filter(|c| c.1 >> own & 1 != 0).map(|c| c.2.indices).max().unwrap_or(0);
    // (entries are not freed while this thread is making the frame)
    if !ledger::making(frame, super::frame) {
        ledger::made();
        return STATE_TREES;
    }
    for (sub, mask, c) in &chunks {
        if mask >> own & 1 == 0 {
            continue;
        }
        if c.indices < least && !(unknown && c.indices == largest) {
            whole = whole.saturating_add(c.indices / 3);
            continue;
        }
        let Some(binding) = engine::binding(mesh, *sub) else {
            waiting = true;
            continue;
        };
        match table::find(c, binding, frame) {
            Some(e) if e.tree_in(frame).is_some() => {
                e.used.store(frame, Relaxed);
            }
            Some(e) => {
                e.used.store(frame, Relaxed);
                if e.state.load(Relaxed) == table::NOTHING { whole = whole.saturating_add(c.indices / 3) } else { waiting = true }
            }
            None => {
                waiting = true;
                #[cfg(feature = "rust-build")]
                super::service::request(c, binding, frame);
            }
        }
        if unknown {
            break; // (one is enough for the builder to have the mesh)
        }
    }
    ledger::made();
    if waiting || unknown {
        STATE_TREES
    } else {
        whole.min(STATE_MATERIAL - 1)
    }
}
/// The materials of a proxy's level move nothing in any pass: its trees may stand for it.
unsafe fn still(proxy: usize, level: u8) -> bool {
    let byte = |at: usize| *((proxy + at) as *const u8);
    let (first, n) = (usize::from(byte(290 + 2 * usize::from(level))), usize::from(byte(291 + 2 * usize::from(level))));
    let rows = core::ptr::read_unaligned((proxy + 280) as *const usize);
    n != 0
        && rows != 0
        && (first..first + n).all(|i| {
            let row = rows + 48 * i;
            let template = core::ptr::read_unaligned(row as *const usize);
            template != 0 && contract::known(core::ptr::read_unaligned((template + contract::TEMPLATE_KEY) as *const u32), *((row + 42) as *const u8)) == Some(contract::Verdict::Levels)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a frame may have is one for the process: the tests that spend it go one after another.
    fn alone() -> std::sync::MutexGuard<'static, ()> {
        static ONE: Mutex<()> = Mutex::new(());
        ONE.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lens() -> Lens {
        // looking along +y, 90 degrees across, half a pixel of 600 a metre
        Lens { axes: [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]], side: [1.0, 1.0], slack: 0.12, turn: 0.05, per_metre: 0.5 / 600.0 }
    }
    fn at(y: f32, half: f32) -> Body {
        Body { bounds: [-half, y - half, -half, half, y + half, half], scale: 1.0 }
    }

    #[test]
    fn what_is_allowed_grows_with_the_distance_and_is_no_more_than_the_pixels() {
        let (l, eye) = (lens(), [0; 3]);
        let mut before = 0.0;
        for y in 2..200 {
            let a = allowed(&at(y as f32, 0.5), &l, &eye, 2.0).unwrap();
            assert!(a > before, "at {y} m");
            // a pixel at its nearest point, straight ahead, is never less than what is allowed
            assert!(a * 600.0 / (y as f32 - 0.5) <= 1.0, "at {y} m: {a}");
            before = a;
        }
        // from anywhere in the world, to a millimetre; and around the eye nothing is allowed
        let far = [131_072 * 4000, -131_072 * 3000, 131_072 * 50];
        let there = Body { bounds: [3999.5, -2990.5, 49.5, 4000.5, -2989.5, 50.5], scale: 1.0 };
        let (a, b) = (allowed(&there, &l, &far, 1.0).unwrap(), allowed(&at(10.0, 0.5), &l, &eye, 1.0).unwrap());
        assert!((a - b).abs() < 1e-5, "{a} {b}");
        assert_eq!(allowed(&at(0.2, 3.0), &l, &eye, 1.0), Some(0.0));
        // behind: nobody sees it
        assert_eq!(allowed(&at(-10.0, 1.0), &l, &eye, 1.0), None);
    }
    #[test]
    fn a_mesh_is_known_until_it_is_another() {
        let e = Errors { count: 7, bindings: 0x5000, finest: 0, errors: [0.0, 0.01, 0.05, -1.0, 0.0, 0.0, 0.0, 0.0], triangles: [900, 400, 100, 20, 0, 0, 0, 0] };
        let mesh = 0x7FF0_1234_5670;
        assert!(missing(mesh, 7, 0x5000));
        publish(mesh, e);
        assert!(!missing(mesh, 7, 0x5000) && missing(mesh, 8, 0x5000) && missing(mesh, 7, 0x5010));
        let row = Row::of(mesh);
        row.put(mesh, &e);
        assert_eq!(row.get(mesh, 7, 0x5000).map(|(_, e)| e), Some(e));
        // another mesh in its place, cut into as many chunks: what is known is that one's
        let other = Errors { errors: [0.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], ..e };
        publish(mesh, other);
        assert_eq!(row.get(mesh, 7, 0x5000).map(|(_, e)| e), Some(other));
        assert_eq!([row.get(mesh, 8, 0x5000), row.get(mesh, 7, 0x5010), row.get(mesh + 16, 7, 0x5000)], [None; 3]);
    }
    #[test]
    fn few_change_in_one_frame() {
        let _one = alone();
        let f = 1 << 33 | 77;
        assert!(room(f, 40_000) && room(f, 20_000) && !room(f, 1), "sixty thousand triangles");
        assert!(room(f + 1, 200_000) && !room(f + 1, 1), "a large one comes alone");
        assert!(room(f + 2, 1) && room(f + 2, 1));
    }

    #[test]
    fn what_was_said_is_said_again_for_a_few_frames() {
        let proxy = 0x7FF6_1234_5670usize;
        let (said, frames) = Said::of(proxy, 77);
        assert!((AGAIN..AGAIN + 4).contains(&frames));
        said.put(proxy, 2, 0, 77, 1234);
        assert_eq!([said.get(proxy, 2), said.get(proxy, 1), said.get(proxy + 16, 2)], [Some((0, 77, 1234)), None, None]);
        // four of one line do not take each other's place; the fifth takes that of the one said the longest ago
        let line = |p: usize| (p as u64 >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 53;
        let others: Vec<usize> = (1..).map(|i| proxy + 16 * i).filter(|p| line(*p) == line(proxy)).take(4).collect();
        for (i, p) in others[..3].iter().enumerate() {
            Said::of(*p, 78 + i as u32).0.put(*p, 1, 0, 78 + i as u32, 0);
        }
        let there = |p: usize| Said::of(p, 90).0.get(p, 1).is_some() || Said::of(p, 90).0.get(p, 2).is_some();
        assert!(there(proxy) && others[..3].iter().all(|p| there(*p)));
        Said::of(others[3], 91).0.put(others[3], 1, 0, 91, 0);
        assert!(!there(proxy) && others.iter().all(|p| there(*p)));
    }
    #[test]
    fn who_began_to_change_goes_on_with_it() {
        let _one = alone();
        // two things of 40 000 triangles: one a frame may begin, the other has to wait; the first one keeps its place
        let ws = [0, 1].map(|_| {
            let w = world(&[(1u8, 900u32), (1, 300), (2, 90)], 10.0);
            publish(w.mesh.as_ptr() as usize, Errors { count: 3, bindings: w.bindings.as_ptr() as usize, finest: 0, errors: [0.0, 0.03, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], triangles: [40_000, 30, 0, 0, 0, 0, 0, 0] });
            w
        });
        let ask = |w: &World, frame: u64, held: Option<i8>| {
            let s = Snapshot { enabled: 2, lens: lens(), frame, ..Default::default() };
            unsafe { chosen(w.proxy.as_ptr() as usize, 1, &s, 2.0, held) }
        };
        // (that all of it can be drawn is found in the frame that is made, and holds for some)
        ws.iter().for_each(|w| assert!(ask(w, super::frame(), Some(0)).is_some()));
        let f = super::frame() + 40;
        assert_eq!([ask(&ws[0], f, None), ask(&ws[1], f, None)], [Some((0, 39_970)), None]);
        // whoever is asked first in the next frame
        assert_eq!([ask(&ws[1], f + 1, None), ask(&ws[0], f + 1, Some(0))], [Some((0, 39_970)); 2]);
    }
    #[test]
    fn what_is_too_much_is_asked_for_less() {
        let mut now = 1.0;
        for _ in 0..3 {
            now = pressed(now, 301, 300);
        }
        assert!((now - 1.953125).abs() < 1e-6);
        assert_eq!([pressed(now, 300, 300), pressed(now, 225, 300), pressed(1.0, 0, 300), pressed(60.0, 9, 0)], [now, now, 1.0, 64.0]);
        let mut frames = 0;
        while now > 1.0 {
            (now, frames) = (pressed(now, 100, 300), frames + 1);
        }
        assert_eq!(frames, 34);
        // where every object takes less the more is allowed, it comes to rest below what a frame may have
        let spent = |now: f32| (1000.0 / now) as u32;
        let mut now = 1.0;
        for _ in 0..200 {
            now = pressed(now, spent(now), 300);
        }
        assert!((225..=300).contains(&spent(now)), "{now}");
        assert_eq!(pressed(now, spent(now), 300), now);
    }

    /// A proxy with a mesh of a few levels, as the engine lays them out: only what is read.
    struct World {
        proxy: Vec<u8>,
        mesh: Vec<u8>,
        descriptions: Vec<u8>,
        bindings: Vec<u8>,
        rows: Vec<u8>,
        template: Vec<u8>,
    }
    fn put<T: Copy>(to: &mut [u8], at: usize, v: T) {
        assert!(at + size_of::<T>() <= to.len());
        // SAFETY: within the slice, checked.
        unsafe { core::ptr::write_unaligned(to.as_mut_ptr().add(at).cast(), v) };
    }
    /// Chunks: of which levels, how many indices.
    fn world(chunks: &[(u8, u32)], metres: f32) -> World {
        const METAL_BASE: u32 = 0xEC51_FC55;
        let n = chunks.len();
        let mut w = World { proxy: vec![0; 512], mesh: vec![0; 0x100], descriptions: vec![0; engine::CHUNK_BYTES * n], bindings: vec![0; engine::BINDING_BYTES * n], rows: vec![0; 48 * n], template: vec![0; 512] };
        for (i, (mask, indices)) in chunks.iter().enumerate() {
            let d = &mut w.descriptions[engine::CHUNK_BYTES * i..];
            put(d, 232, *indices);
            put(d, 244, 2u8);
            put(d, 245, *mask);
            put(&mut w.bindings[engine::BINDING_BYTES * i..], 116, 5u32);
            put(&mut w.rows[48 * i..], 0, w.template.as_ptr() as usize);
            put(&mut w.rows[48 * i..], 42, 2u8);
        }
        put(&mut w.template, contract::TEMPLATE_KEY, METAL_BASE);
        put(&mut w.mesh, 0xA0, w.descriptions.as_ptr() as usize);
        put(&mut w.mesh, 0xA8, n as u32);
        put(&mut w.mesh, 0xC0, w.bindings.as_ptr() as usize);
        put(&mut w.proxy, 216, w.mesh.as_ptr() as usize);
        put(&mut w.proxy, 280, w.rows.as_ptr() as usize);
        put(&mut w.proxy, 24, [[1.0f32, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]]);
        put(&mut w.proxy, 276, u32::MAX);
        put(&mut w.proxy, 80, at(metres, 1.0).bounds);
        put(&mut w.proxy, 468, 1i8);
        // all of a level's chunks one behind the other
        for l in 0..3usize {
            let of: Vec<usize> = (0..n).filter(|i| chunks[*i].0 >> l & 1 != 0).collect();
            put(&mut w.proxy, 290 + 2 * l, [of.first().map_or(0, |i| *i as u8), of.len() as u8]);
        }
        w
    }
    #[test]
    fn the_finest_level_is_given_where_the_engines_is_off() {
        let _one = alone();
        let s = Snapshot { enabled: 2, lens: lens(), frame: super::frame(), ..Default::default() };
        let ask = |w: &World, level: i8| unsafe { chosen(w.proxy.as_ptr() as usize, level, &s, 2.0, None) }.map_or(level, |c| c.0);
        let known = |w: &World, errors: [f32; 8]| publish(w.mesh.as_ptr() as usize, Errors { count: 3, bindings: w.bindings.as_ptr() as usize, finest: 0, errors, triangles: [400, 30, 0, 0, 0, 0, 0, 0] });
        // small chunks need no trees: two of the finest level, one of the second, which is off by 3 cm
        let small = [(1u8, 900u32), (1, 300), (2, 90)];
        let e = [0.0, 0.03, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
        let w = world(&small, 10.0);
        assert_eq!(ask(&w, 1), 1, "nobody measured it");
        known(&w, e);
        // a pixel at 9 m is 15 mm
        assert_eq!(ask(&w, 1), 0);
        // far enough away it is the engine's, but not at once for one that is shown with the finest
        let far = |metres: f32, shown: i8| {
            let mut w = world(&small, metres);
            put(&mut w.proxy, 468, shown);
            known(&w, e);
            ask(&w, 1)
        };
        assert_eq!([far(19.0, 1), far(26.0, 1), far(26.0, 0), far(40.0, 0), far(-20.0, 1)], [0, 1, 0, 1, 1]);
        // a level that is as good, one nobody could read
        for errors in [[0.0; 8], [0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0], [0.0, 0.002, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]] {
            let w = world(&small, 10.0);
            known(&w, errors);
            assert_eq!(ask(&w, 1), 1);
        }
        // of three levels the coarsest that will do, from the last one
        let three = |errors: [f32; 3], metres: f32, shown: i8| {
            let mut w = world(&[(1u8, 900u32), (2, 300), (4, 90)], metres);
            put(&mut w.proxy, 468, shown);
            let mut e = Errors { count: 3, bindings: w.bindings.as_ptr() as usize, finest: 0, errors: [0.0; 8], triangles: [300, 100, 30, 0, 0, 0, 0, 0] };
            e.errors[..3].copy_from_slice(&errors);
            publish(w.mesh.as_ptr() as usize, e);
            ask(&w, 2)
        };
        assert_eq!([three([0.0, 0.004, 0.05], 10.0, 2), three([0.0, 0.03, 0.05], 10.0, 2), three([0.0, 0.004, 0.005], 10.0, 2)], [1, 0, 2]);
        // one that could not be read is none; a finer one that is shown stays a little longer
        assert_eq!([three([0.0, -1.0, 0.05], 10.0, 2), three([0.0, 0.011, 0.05], 10.0, 2), three([0.0, 0.011, 0.05], 10.0, 0)], [0, 1, 0]);
        // twice as large is twice as far off
        let mut w = world(&small, 40.0);
        put(&mut w.proxy, 24, [[2.5f32, 0.0, 0.0, 0.0], [0.0, 2.5, 0.0, 0.0], [0.0, 0.0, 2.5, 0.0]]);
        known(&w, e);
        assert_eq!(ask(&w, 1), 0);
        // given instances it has none of its own there, but the middle of its box: theirs count, wherever they are
        let rows = |k: f32| [[k, 0.0, 0.0, 0.0], [0.0, k, 0.0, 0.0], [0.0, 0.0, k, 0.0f32]];
        let instances = |scales: &[f32], persistent: bool, flags: u16| {
            let mut w = world(&small, 40.0);
            let of: Vec<[[f32; 4]; 3]> = scales.iter().map(|k| rows(*k)).collect();
            put(&mut w.proxy, 234, flags);
            put(&mut w.proxy, 272, of.len() as u32);
            if persistent {
                const AT: u32 = 100_000;
                unsafe { engine::persistent_uploaded(of.as_ptr().cast(), 12 * of.len() as u32, AT) };
                put(&mut w.proxy, 276, AT);
            } else {
                put(&mut w.proxy, 264, of.as_ptr() as usize);
            }
            known(&w, e);
            ask(&w, 1)
        };
        assert_eq!([instances(&[1.0], false, 0), instances(&[2.5], false, 0), instances(&[1.0, 2.5, 1.0], false, 0)], [1, 0, 0]);
        assert_eq!([instances(&[1.0, 1.0], true, 0), instances(&[1.0, 2.5], true, 0)], [1, 0]);
        // too many of them, those in cells, one that is nothing yet: the engine's
        assert_eq!([instances(&[2.5; 32], false, 0), instances(&[2.5; 33], false, 0), instances(&[2.5; 2], false, 0x2000), instances(&[2.5, 0.0], false, 0)], [0, 1, 1, 1]);
        // what bends is not touched
        let mut w = world(&small, 10.0);
        put(&mut w.descriptions[engine::CHUNK_BYTES..], 244, 3u8);
        known(&w, e);
        assert_eq!(ask(&w, 1), 1);
        // a material that moves its vertices; a large chunk whose tree is not there; too much that is drawn whole
        let mut w = world(&small, 10.0);
        put(&mut w.template, contract::TEMPLATE_KEY, 0x5A20_7DF5u32);
        known(&w, e);
        assert_eq!(ask(&w, 1), 1);
        let w = world(&[(1, 30_000), (1, 300), (2, 90)], 10.0);
        known(&w, e);
        assert_eq!(ask(&w, 1), 1);
        let many: Vec<(u8, u32)> = (0..9).map(|_| (1, 1200)).chain([(2, 90)]).collect();
        let w = world(&many, 10.0);
        publish(w.mesh.as_ptr() as usize, Errors { count: 10, bindings: w.bindings.as_ptr() as usize, finest: 0, errors: e, triangles: [3600, 30, 0, 0, 0, 0, 0, 0] });
        assert_eq!(ask(&w, 1), 1);
    }
}
