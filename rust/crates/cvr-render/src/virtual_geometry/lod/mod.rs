//! Mode 6: every chunk of the main view drawn with as many triangles as its size on the screen needs.
//!
//! The engine's mesh LODs are made for a flat screen (~32 pixels a degree); a headset's eye buffer has about a third
//! of that, so most triangles are smaller than a pixel. Each chunk the main view draws gets a chain of index lists
//! over the engine's OWN vertex buffer (tools/virtual_geometry/src/vg_lod_chain.cpp): the vertex shader, skinning,
//! velocity, materials and single-pass stereo stay as they are, only the index buffer of the draw changes. No GPU work
//! of ours runs inside the engine's command lists.
//!
//! A level is chosen per INSTANCE, for both eyes at once, by how far its error can move a point on either picture
//! (lens.rs). Every pass of a frame (depth prepass, G-buffer, velocity) chooses the same triangles: all of them read one
//! snapshot of the frame, levels appear and go between two frames only (life.rs), and what a chunk's material does in
//! every one of its passes is known before the first (contract.rs). What was really drawn is in ledger.rs.

#![allow(unsafe_op_in_unsafe_fn)]
pub mod cache;
pub mod made;
pub mod contract;
pub mod engine;
pub mod finer;
#[cfg(feature = "rust-build")]
pub mod fences;
pub mod ledger;
pub mod lens;
pub mod life;
pub mod motion;
pub mod ranges;
#[cfg(feature = "rust-build")]
pub mod service;
pub mod settings;
pub mod table;

use core::cell::{Cell, UnsafeCell};
use core::ffi::c_void;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use contract::Verdict;
use engine::{Batch, Chunk, BINDING_BYTES};
use ledger::{Row, Sum};
use lens::{Extent, Lens};
use table::{Bounds, Entry, Level};
use windows::Win32::Graphics::Direct3D12::D3D12_INDEX_BUFFER_VIEW;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16_UINT;

/// CyberpunkVR_VirtualGeometryMode's value for this path.
pub const MODE: u32 = 6;

/// Totals since the start: see `STAT_*`.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryLodStats: [AtomicU64; STATS] = [const { AtomicU64::new(0) }; STATS];
/// Bit 0: every pass' choice for an instance is checked against the frame's first one (STAT_INCONSISTENT); bit 1: the
/// time the planning takes is counted (STAT_CYCLES); bit 2: chunks nothing of ours is drawn for are counted too; bit 3:
/// neither the contracts nor what moves a pipeline's vertices are asked (to see what comes of it); bit 4: every draw's
/// way to the GPU is written to log/vg_ledger.jsonl.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryLodCheck: AtomicU32 = AtomicU32::new(0);
/// 1: skinned chunks outside both eyes' view are not drawn.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryLodCull: AtomicU32 = AtomicU32::new(1);
/// A chunk's index count: the chunks that have it are left out of the picture (to see what they are).
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryLodSkip: AtomicU32 = AtomicU32::new(0);
/// 1: every mesh the builder gets, and some of the poses it is drawn in, is written to log/vg_raw
/// (tools/virtual_geometry/src/vg_lod_tool.cpp reads them); 2:
/// every mesh is read back again 150 frames later and compared.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryLodRaw: AtomicU32 = AtomicU32::new(0);
/// 1: the table written to log/vg_lod.jsonl once.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryLodDump: AtomicU32 = AtomicU32::new(0);

/// Faults on purpose, for the checks of what follows them (`FAULT_*`): each bit is one, taken once, but the first, which
/// lasts while it is set.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryLodFault: AtomicU32 = AtomicU32::new(0);
/// The GPU's word that an upload is over is not heard.
pub const FAULT_LATE: u32 = 1;
/// No memory for an upload; it cannot be mapped; the list cannot be closed; the queue cannot be told to signal, with an
/// upload of ours or with the engine's lists; the device is another one.
pub const FAULT_BUFFER: u32 = 2;
pub const FAULT_MAP: u32 = 4;
pub const FAULT_CLOSE: u32 = 8;
pub const FAULT_SIGNAL: u32 = 16;
pub const FAULT_ENGINE_SIGNAL: u32 = 32;
pub const FAULT_DEVICE: u32 = 64;
fn fault(which: u32) -> bool {
    let set = CyberpunkVR_VirtualGeometryLodFault.load(Relaxed) & which != 0;
    if set && which != FAULT_LATE {
        CyberpunkVR_VirtualGeometryLodFault.fetch_and(!which, Relaxed);
    }
    set
}

/// How much farther the engine keeps a rigid mesh's finer LODs, in percent (100 or less: as authored). The chains take
/// the triangles back out where they are not to be seen.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryDetail: AtomicU32 = AtomicU32::new(100);

/// Frames `CyberpunkVR_VirtualGeometryLodStages` holds.
const STAGE_FRAMES: usize = 64;
/// LodCheck 1: the instances each of the last frames' stages chose for, by the frame of the snapshot they read. A
/// snapshot that changed while a frame was recorded shows as one short frame and one long one.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryLodStages: [AtomicU32; STAGE_FRAMES * 64] = [const { AtomicU32::new(0) }; STAGE_FRAMES * 64];

pub const STAT_FRAMES: usize = 0;
pub const STAT_BATCHES: usize = 1;
pub const STAT_INSTANCES: usize = 2;
pub const STAT_SOURCE_TRIANGLES: usize = 3;
pub const STAT_DRAWN_TRIANGLES: usize = 4;
pub const STAT_REDUCED_INSTANCES: usize = 5;
pub const STAT_DRAWS: usize = 6;
pub const STAT_PLAN_MISSED: usize = 7;
pub const STAT_WAITING: usize = 8;
pub const STAT_CHECKED: usize = 9;
pub const STAT_INCONSISTENT: usize = 10;
pub const STAT_ENTRIES: usize = 11;
pub const STAT_READY: usize = 12;
pub const STAT_NOTHING: usize = 13;
pub const STAT_POOL_BYTES: usize = 14;
pub const STAT_READBACK_BYTES: usize = 15;
pub const STAT_BUILD_US: usize = 16;
pub const STAT_BUILD_TRIANGLES: usize = 17;
pub const STAT_QUEUED: usize = 18;
pub const STAT_EVICTED: usize = 19;
pub const STAT_REJECTED: usize = 20;
pub const STAT_BEGINS: usize = 21;
pub const STAT_LATE: usize = 22;
pub const STAT_FOCAL_X100: usize = 23;
pub const STAT_OUTSIDE: usize = 24;
pub const STAT_HIDDEN: usize = 25;
pub const STAT_BOXES: usize = 26;
pub const STAT_BOXES_OUT: usize = 27;
pub const STAT_READ_AGAIN: usize = 28;
pub const STAT_READ_DIFFERS: usize = 29;
pub const STAT_BOXES_PERSISTENT: usize = 30;
/// Clock cycles over all recording threads: planning batches of persistent, of the frame's own and of skinned
/// instances, and sending the planned draws.
pub const STAT_CYCLES: usize = 31;
/// Draws a plan was made for, by what moves their pipeline's vertices (`motion::Motion`).
pub const STAT_MOTION: usize = 35;
// (the slots end here: whoever reads them knows their number. What came later is in the ledger's export.)
const STATS: usize = STAT_MOTION + motion::KINDS;

#[inline]
fn add(stat: usize, n: u64) {
    CyberpunkVR_VirtualGeometryLodStats[stat].fetch_add(n, Relaxed);
}
thread_local! {
    static COUNTED: UnsafeCell<(u64, [u64; STATS])> = const { UnsafeCell::new((0, [0; STATS])) };
}
/// What the recording threads count for every batch: summed by the thread, added to the totals once a frame.
#[inline]
fn count(stats: &[(usize, u64)], frame: u64) {
    COUNTED.with(|c| {
        // SAFETY: this thread's own, not held over another call.
        let (at, sums) = unsafe { &mut *c.get() };
        if *at != frame {
            *at = frame;
            for (stat, n) in sums.iter_mut().enumerate().filter(|(_, n)| **n != 0) {
                add(stat, core::mem::take(n));
            }
        }
        for &(stat, n) in stats {
            sums[stat] += n;
        }
    });
}
#[inline]
fn checking() -> bool {
    CyberpunkVR_VirtualGeometryLodCheck.load(Relaxed) & 1 != 0
}
#[inline]
pub fn cycles() -> u64 {
    // SAFETY: every x64 processor has it.
    unsafe { core::arch::x86_64::_rdtsc() }
}
#[inline]
pub(super) fn put(stat: usize, n: u64) {
    CyberpunkVR_VirtualGeometryLodStats[stat].store(n, Relaxed);
}

// ---- the frame

/// What every choice of a frame is made from.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Snapshot {
    frame: u64,
    /// 1: mode 6 draws it; 2: mode 7 does, whose groups see it by `seen_by_groups`.
    enabled: u32,
    /// The view volumes are known: what is outside both is not drawn.
    cull: u32,
    /// The held camera's place, in the engine's 1/131072 m, and what is seen from it.
    eye: [i32; 3],
    lens: Lens,
    /// The left eye: what the planes are relative to.
    origin: [i32; 3],
    /// Each eye's left, right, bottom, top and near planes, inwards.
    planes: [[[f32; 4]; 5]; 2],
    /// Where the eyes are, from there.
    at: [[f32; 3]; 2],
    /// What each eye's matrices make of a point from there: x, y, z and w.
    clip: [[[f32; 4]; 4]; 2],
    /// `Seen::gaze`.
    gaze: [f32; 4],
    /// What mode 7 draws the frame's instances by.
    books: super::groups::once::Pair,
}
const WORDS: usize = core::mem::size_of::<Snapshot>() / 8;
const _: () = assert!(core::mem::size_of::<Snapshot>() % 8 == 0);
static SEQUENCE: AtomicU64 = AtomicU64::new(0);
static SNAPSHOT: [AtomicU64; WORDS] = [const { AtomicU64::new(0) }; WORDS];
fn publish(s: &Snapshot) {
    // SAFETY: plain numbers without padding, a whole number of words.
    let words: [u64; WORDS] = unsafe { core::mem::transmute(*s) };
    let n = SEQUENCE.load(Relaxed);
    SEQUENCE.store(n + 1, Relaxed);
    core::sync::atomic::fence(Release);
    for (to, from) in SNAPSHOT.iter().zip(words) {
        to.store(from, Relaxed);
    }
    SEQUENCE.store(n + 2, Release);
}
/// The frame's snapshot, read once a frame by each recording thread.
#[inline]
fn snapshot() -> Snapshot {
    thread_local! {
        static HELD: UnsafeCell<(u64, Snapshot)> = const { UnsafeCell::new((u64::MAX, Snapshot {
            frame: 0, enabled: 0, cull: 0, eye: [0; 3], lens: Lens::NONE, origin: [0; 3], planes: [[[0.0; 4]; 5]; 2], at: [[0.0; 3]; 2], clip: [[[0.0; 4]; 4]; 2], gaze: [0.0; 4], books: super::groups::once::Pair { held: 0, own: 0 },
        })) };
    }
    HELD.with(|h| {
        // SAFETY: this thread's own; never exposed across calls.
        let held = unsafe { &mut *h.get() };
        loop {
            let n = SEQUENCE.load(Acquire);
            if held.0 == n {
                return held.1;
            }
            let words: [u64; WORDS] = core::array::from_fn(|i| SNAPSHOT[i].load(Relaxed));
            core::sync::atomic::fence(Acquire);
            if n & 1 == 0 && SEQUENCE.load(Relaxed) == n {
                // SAFETY: the words `publish` stored.
                *held = (n, unsafe { core::mem::transmute::<[u64; WORDS], Snapshot>(words) });
            } else {
                core::hint::spin_loop();
            }
        }
    })
}
pub fn frame() -> u64 {
    SNAPSHOT[0].load(SeqCst)
}
/// The frame's snapshot for a thread about to make a draw: nothing the frame may draw is freed before `ledger::made`.
/// None: nothing of ours in this one.
#[inline]
fn hold(skinned: bool) -> Option<Snapshot> {
    loop {
        let s = snapshot();
        // (mode 7 has a tree for a rigid chunk, and the chain for one with a skeleton)
        if s.enabled != 1 && !(s.enabled == 2 && skinned && super::groups::errors_allowed()) {
            return None;
        }
        if super::groups::recording() {
            // (what the span reads is announced until its end)
            return super::groups::announced().then_some(s);
        }
        if ledger::making(s.frame, frame) {
            return Some(s);
        }
        ledger::made();
        if frame() == s.frame {
            return None; // no place left for this thread
        }
    }
}

const UNITS: f64 = 131_072.0;

/// The frame as mode 7's shader gets it (shaders/hlsl/vg_group_cut.hlsl `View`, but for its last two words): the planes of
/// both eyes, the held camera, the eyes.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Seen {
    pub planes: [[[f32; 4]; 5]; 2],
    pub origin: [i32; 3],
    pub how: u32,
    pub held: [i32; 3],
    pub slack: f32,
    pub axes: [[f32; 4]; 3],
    pub eyes: [[f32; 4]; 2],
    pub output: [u32; 2],
    /// Of groups/gpu.rs, which knows this frame's depth: the bytes of an eye's levels, their count.
    pub depths: [u32; 2],
    pub clip: [[[f32; 4]; 4]; 2],
    /// Where the eyes look, from the held camera, of unit length; w 0: it is not known.
    pub gaze: [f32; 4],
    pub levels: [[u32; 4]; 12],
}
/// Depth over the distance w ahead, of a camera's rows: `part` + `first` / w.
fn depth_of(e: &[[f32; 4]; 4]) -> Option<(f32, f32)> {
    let ahead = [e[3][0], e[3][1], e[3][2]];
    let n = dot(&ahead, &ahead);
    let part = dot(&[e[2][0], e[2][1], e[2][2]], &ahead) / n;
    let first = e[2][3] - part * e[3][3];
    (n > 1e-6 && part.is_finite() && first.is_finite()).then_some((part, first))
}
/// The first eye's near plane as the depth has it, in micrometres; the same as `part` (x 1e9) behind it.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryNear: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
impl Seen {
    /// Depth is 1 at the near plane and falls with the distance, for both eyes: what `HIDDEN` takes it for.
    pub fn falls(&self) -> bool {
        self.clip.iter().all(|e| depth_of(e).is_some_and(|(part, first)| first > 0.0 && part.abs() < 1e-3))
    }
}
impl Snapshot {
    fn seen(&self, how: u32) -> Seen {
        let l = &self.lens;
        let axis = |i: usize, w: f32| [l.axes[i][0], l.axes[i][1], l.axes[i][2], w];
        let [a, b] = self.at;
        Seen {
            planes: self.planes,
            origin: self.origin,
            how,
            held: self.eye,
            slack: l.slack,
            axes: [axis(0, l.side[0]), axis(1, l.side[1]), axis(2, l.per_metre)],
            eyes: [[a[0], a[1], a[2], l.turn], [b[0], b[1], b[2], 0.0]],
            clip: self.clip,
            gaze: self.gaze,
            ..Default::default()
        }
    }
}
/// For a thread that records a span of mode 7: the frame it is in and its books. Nothing the frame may draw is freed until it
/// calls `ledger::made`, whatever this returns.
pub fn seen_by_groups() -> Option<(u64, super::groups::once::Pair)> {
    let s = snapshot();
    (s.enabled == 2 && s.lens != Lens::NONE && ledger::making(s.frame, frame)).then_some((s.frame, s.books))
}

/// The size an eye of the main view is drawn at, in every mode: what the upscaler gets.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryTarget: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
/// The main view was prepared (asym_projection.rs), before the frame's recording: `world_plane` is its camera.
pub fn begin_frame(world_plane: usize) {
    if let Some(size) = (world_plane != 0).then(|| cvr_engine::code::read::<[u32; 2]>(world_plane + 0x378)).flatten() {
        CyberpunkVR_VirtualGeometryTarget.iter().zip(size).for_each(|(to, n)| to.store(n, Relaxed));
    }
    let groups = super::mode() == super::groups::MODE;
    let on = (super::mode() == MODE || groups) && !super::force_fallback_active();
    #[cfg(feature = "rust-build")]
    if super::groups::pictures::on() {
        if let Some(eyes) = main_cameras(world_plane) {
            let origin = eyes[0].at;
            let at = core::array::from_fn(|e| core::array::from_fn(|i| ((i64::from(eyes[e].at[i]) - i64::from(origin[i])) as f64 / UNITS) as f32));
            super::groups::pictures::cameras((core::array::from_fn(|e| eyes[e].clip(&origin)), at, origin));
        }
    }
    let mut s = snapshot();
    let (was, was_at) = (s.lens, s.eye);
    if !on && s.enabled == 0 {
        return;
    }
    contract::invalidate();
    add(STAT_BEGINS, 1);
    s.frame += 1;
    s.enabled = 0;
    if on {
        if let Some(eyes) = main_cameras(world_plane) {
            if !s.lens.covers(&s.eye, &eyes) {
                s.eye = core::array::from_fn(|i| ((i64::from(eyes[0].at[i]) + i64::from(eyes[1].at[i])) / 2) as i32);
                s.lens = Lens::between(&s.eye, &eyes).unwrap_or(Lens::NONE);
            }
            if s.lens.slack > 0.0 {
                let pixels = super::CyberpunkVR_VirtualGeometryErrorPx.load(Relaxed) as f32 * 0.01;
                let focal = eyes[0].focal.max(eyes[1].focal);
                let new_per_metre = pixels.clamp(0.0, 16.0) / focal;
                let rebuilt = s.lens != was || s.eye != was_at;
                if rebuilt || (new_per_metre - s.lens.per_metre).abs() > s.lens.per_metre * 1e-4 {
                    s.lens.per_metre = new_per_metre;
                }
                s.origin = eyes[0].at;
                s.planes = core::array::from_fn(|e| eyes[e].planes(&s.origin));
                s.at = core::array::from_fn(|e| core::array::from_fn(|i| ((i64::from(eyes[e].at[i]) - i64::from(s.origin[i])) as f64 / UNITS) as f32));
                s.clip = core::array::from_fn(|e| eyes[e].clip(&s.origin));
                s.gaze = gaze(&s.lens);
                if let Some((part, first)) = depth_of(&s.clip[0]) {
                    CyberpunkVR_VirtualGeometryNear[0].store((first * 1e6) as i32 as u32, Relaxed);
                    CyberpunkVR_VirtualGeometryNear[1].store((part * 1e9) as i32 as u32, Relaxed);
                }
                s.cull = u32::from(CyberpunkVR_VirtualGeometryLodCull.load(Relaxed) != 0);
                s.enabled = if groups { 2 } else { 1 };
                put(STAT_FOCAL_X100, (focal * 100.0) as u64);
            }
        }
    }
    if s.enabled == 2 && s.lens.slack > 0.0 {
        s.books = super::groups::begin_frame(s.frame, s.books, s.lens != was || s.eye != was_at, &mut s.seen(0));
    }
    // what changes between two frames changes here: nobody draws this one yet
    engine::persistent_settle(s.enabled != 0);
    life::turn(s.frame);
    for n in &CyberpunkVR_VirtualGeometryLodStages[(s.frame as usize % STAGE_FRAMES) * 64..][..64] {
        n.store(0, Relaxed);
    }
    let further = if s.enabled != 0 { (CyberpunkVR_VirtualGeometryDetail.load(Relaxed) as f32 * 0.01).clamp(1.0, 1000.0) } else { 1.0 };
    FURTHER.store((further * further).to_bits(), Relaxed);
    publish(&s);
}
/// What the last look of the eyes was, in an export's words: 0 not known, 1 the headset's, 2 the test's.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryGazeSource: AtomicU32 = AtomicU32::new(0);
/// Where the eyes look: the headset's own word when it is not older than 120 ms (cvr_xr::eye_gaze), or the test's angles
/// (CyberpunkVR_VirtualGeometryTestGaze*); w 0: nobody knows, and every place is looked at.
fn gaze(lens: &Lens) -> [f32; 4] {
    let (yaw, pitch) = (super::test_gaze_yaw_x10(), super::test_gaze_pitch_x10());
    // right, up and ahead
    let (source, to) = if yaw != 0 || pitch != 0 {
        let ((sy, cy), (sp, cp)) = ((yaw as f32 * 0.1).to_radians().sin_cos(), (pitch as f32 * 0.1).to_radians().sin_cos());
        (2, [sy * cp, sp, cy * cp])
    } else {
        headset_gaze().map_or((0, [0.0; 3]), |d| (1, [d[0], d[1], -d[2]]))
    };
    let world: [f32; 3] = core::array::from_fn(|k| (0..3).map(|i| lens.axes[i][k] * to[i]).sum());
    let n = dot(&world, &world).sqrt();
    let known = source != 0 && n > 0.5 && n.is_finite();
    CyberpunkVR_VirtualGeometryGazeSource.store(if known { source } else { 0 }, Relaxed);
    if known { [world[0] / n, world[1] / n, world[2] / n, 1.0] } else { [0.0; 4] }
}
/// The headset's word: right, up and back.
#[cfg(feature = "rust-build")]
fn headset_gaze() -> Option<[f32; 3]> {
    const FRESH_US: u64 = 120_000;
    let g = cvr_xr::eye_gaze::snapshot();
    // (by the tracker's last new sample: one that is stuck gives the same one again in every frame)
    (g.sample_valid && cvr_xr::tracking::now_us().saturating_sub(g.new_us) <= FRESH_US).then_some(g.dir)
}
#[cfg(not(feature = "rust-build"))]
fn headset_gaze() -> Option<[f32; 3]> {
    None
}
/// The square of CyberpunkVR_VirtualGeometryDetail as this frame has it.
static FURTHER: AtomicU32 = AtomicU32::new(0x3F80_0000);
/// One eye's camera (lens.rs).
struct Eye {
    at: [i32; 3],
    /// World to view, for row vectors, without the translation.
    view: [f32; 16],
    projection: [f32; 16],
    /// Right, up and ahead in the world, of unit length.
    axes: [[f32; 3]; 3],
    /// The tangents of the farther of its left and right, of its upper and lower side.
    side: [f32; 2],
    /// Pixels one metre covers at one metre (the larger axis).
    focal: f32,
}
impl Eye {
    /// Its matrices as rows for x, y, z and w of a point relative to `origin`.
    ///
    /// The engine's own matrix has depth 0 at the near plane; what is drawn with it has 1 there and 0 far away.
    fn clip(&self, origin: &[i32; 3]) -> [[f32; 4]; 4] {
        let at: [f32; 3] = core::array::from_fn(|a| ((i64::from(self.at[a]) - i64::from(origin[a])) as f64 / UNITS) as f32);
        let mut rows: [[f32; 4]; 4] = core::array::from_fn(|column| {
            // (what is small is not to be the difference of large numbers: the row that is turned over is, before it is moved)
            let turned = column == 2 && self.projection[14] < 0.0;
            let p = |k: usize| if turned { f64::from(self.projection[k * 4 + 3]) - f64::from(self.projection[k * 4 + 2]) } else { f64::from(self.projection[k * 4 + column]) };
            let row: [f64; 3] = core::array::from_fn(|r| (0..3).map(|k| f64::from(self.view[r * 4 + k]) * p(k)).sum());
            let last = p(3) - (0..3).map(|k| row[k] * f64::from(at[k])).sum::<f64>();
            [row[0] as f32, row[1] as f32, row[2] as f32, last as f32]
        });
        // (without what the turning over left of nothing)
        if rows[2][..3].iter().all(|v| v.abs() < 1e-7) {
            rows[2][..3].fill(0.0);
        }
        rows
    }
    /// The side and near planes, inwards, for points relative to `origin`.
    fn planes(&self, origin: &[i32; 3]) -> [[f32; 4]; 5] {
        let (v, p) = (&self.view, &self.projection);
        let clip = |row: usize, column: usize| (0..3).map(|k| v[row * 4 + k] * p[k * 4 + column]).sum::<f32>();
        let axis = |column: usize| -> [f32; 4] { [clip(0, column), clip(1, column), clip(2, column), p[12 + column]] };
        let (x, y, w) = (axis(0), axis(1), axis(3));
        let at: [f32; 3] = core::array::from_fn(|a| ((i64::from(self.at[a]) - i64::from(origin[a])) as f64 / UNITS) as f32);
        let plane = |sign: f32, side: &[f32; 4]| {
            let mut q: [f32; 4] = core::array::from_fn(|i| w[i] + sign * side[i]);
            let length = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2]).sqrt().max(1e-12);
            q[3] -= q[0] * at[0] + q[1] * at[1] + q[2] * at[2];
            q.map(|c| c / length)
        };
        [plane(1.0, &x), plane(-1.0, &x), plane(1.0, &y), plane(-1.0, &y), plane(0.0, &x)]
    }
}
/// The pixels of an eye's picture. Two eyes have one target, side by side, and the engine gives either of them the size of all
/// of it (engine_stereo.rs halves it for the jitter where that is asked for).
fn eye_size(whole: [u32; 2], own: [u32; 2], two: bool) -> [u32; 2] {
    if two && own[0] == whole[0] { [own[0] / 2, own[1]] } else { own }
}
fn main_cameras(world_plane: usize) -> Option<[Eye; 2]> {
    use cvr_engine::code::read;
    if world_plane == 0 {
        return None;
    }
    let eyes = if read::<u8>(world_plane + 0x399)? & 1 != 0 {
        [read::<usize>(world_plane + 0x3D0)?, read::<usize>(world_plane + 0x3D8)?]
    } else {
        [world_plane; 2]
    };
    if eyes.contains(&0) {
        return None;
    }
    let whole: [u32; 2] = read(world_plane + 0x378)?;
    let eye = |p: usize| Eye::of(read(p)?, read(p + 0x50)?, read(p + 0x190)?, eye_size(whole, read(p + 0x378)?, eyes[0] != eyes[1]));
    Some([eye(eyes[0])?, eye(eyes[1])?])
}

/// At the last Present: the processor's cycles, as everything here is counted in, and QPC. How long a cycle is follows from two
/// of these; it is no constant of the code.
#[no_mangle]
pub static CyberpunkVR_VirtualGeometryClock: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The frame was presented (swapchain.rs), in every mode: what was drawn before the mode was left is still followed.
#[cfg(feature = "rust-build")]
pub fn present(mode: u32) {
    contract::present();
    static LAST: AtomicU32 = AtomicU32::new(0);
    let drawn = match mode {
        _ if super::force_fallback_active() => 0,
        MODE => MODE,
        super::groups::MODE if super::groups::on() => super::groups::MODE,
        _ => 0,
    };
    if LAST.swap(drawn, Relaxed) != drawn {
        // what one mode did is not shown as another's
        ledger::books(ledger::Books::new_epoch);
    }
    super::frames::present(super::groups::counted);
    // SAFETY: the processor's own clock, and a plain system query.
    unsafe {
        CyberpunkVR_VirtualGeometryClock[0].store(core::arch::x86_64::_rdtsc(), Relaxed);
        let mut now = 0i64;
        windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut now);
        CyberpunkVR_VirtualGeometryClock[1].store(now as u64, Relaxed);
    }
    fences::poll();
    // (whichever path draws: what is counted a frame is divided by these)
    if drawn != 0 {
        add(STAT_FRAMES, 1);
    }
    service::tick(mode == MODE || super::groups::trees_wanted(mode));
    ledger::publish(service::device_epoch(), super::telemetry::scene_epoch(), drawn, frame());
    if CyberpunkVR_VirtualGeometryLodDump.swap(0, Relaxed) != 0 {
        service::dump(&super::diagnostics::mapping_log_path().with_file_name("vg_lod.jsonl"));
    }
}

// ---- the engine's own LODs

type PickLevel = unsafe extern "C" fn(*const u8, f32, u8, u8) -> i8;
pub const PICK_LEVEL_RVA: usize = 0x354_C730;
pub static PICK_LEVEL_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// sub_14354C730: a proxy's LOD for the square of its distance; -1 where it is not drawn yet. `lods` is the proxy's
/// count and squared distances (proxy + 244).
///
/// Only rigid meshes (kind 0 at proxy + 238): far from the camera a skeleton moves the joints its coarser LOD needs.
///
/// # Safety
/// The engine's arguments.
pub unsafe extern "C" fn pick_level(lods: *const u8, square: f32, special: u8, last: u8) -> i8 {
    let original: PickLevel = core::mem::transmute(PICK_LEVEL_ORIGINAL.load(Relaxed));
    let level = original(lods, square, special, last);
    let further = f32::from_bits(FURTHER.load(Relaxed));
    if level <= 0 || special != 0 || *lods.sub(244 - 238) != 0 {
        return level;
    }
    let level = if further > 1.0 { original(lods, square / further, special, last).max(0) } else { level };
    finer::choose(lods as usize - 244, level)
}

// ---- the choice

/// A skinned instance outside both eyes' view.
const HIDDEN: u8 = 15;

fn dot(a: &[f32; 3], b: &[f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
/// At least the most a matrix (its columns) stretches any vector: exact when they are at right angles.
#[inline]
pub fn stretch(columns: &[[f32; 3]; 3]) -> f32 {
    let [a, b, c] = columns;
    let (ab, ac, bc) = (dot(a, b).abs(), dot(a, c).abs(), dot(b, c).abs());
    (dot(a, a) + ab + ac).max(dot(b, b) + ab + bc).max(dot(c, c) + ac + bc).sqrt()
}
/// An engine instance: where a mesh point goes, relative to the frame's origin.
struct Placed {
    axes: [[f32; 3]; 3],
    /// Its origin, from the frame's origin and from the held camera.
    at: [f32; 3],
    from_eye: [f32; 3],
    /// The most it stretches an error.
    scale: f32,
}
impl Placed {
    /// # Safety
    /// `transform` is an engine instance: three rows, the translation in 1/131072 m.
    #[inline]
    unsafe fn read(s: &Snapshot, transform: *const u8) -> Option<Self> {
        let f = |i: usize| core::ptr::read_unaligned(transform.cast::<f32>().add(i));
        let t = |r: usize| i64::from(core::ptr::read_unaligned(transform.cast::<i32>().add(4 * r + 3)));
        let relative = |to: &[i32; 3]| -> [f32; 3] { core::array::from_fn(|r| ((t(r) - i64::from(to[r])) as f64 / UNITS) as f32) };
        let axes: [[f32; 3]; 3] = core::array::from_fn(|c| [f(c), f(4 + c), f(8 + c)]);
        let scale = stretch(&axes);
        (scale > 1e-6 && scale < 1e6).then(|| Placed { axes, at: relative(&s.origin), from_eye: relative(&s.eye), scale })
    }
    #[inline]
    fn turn(&self, p: &[f32; 3]) -> [f32; 3] {
        core::array::from_fn(|r| self.axes[0][r] * p[0] + self.axes[1][r] * p[1] + self.axes[2][r] * p[2])
    }
}
/// The level for an instance: the coarsest whose error stays under the frame's limit on both eyes' pictures wherever on the
/// chunk it is, 0 the engine's own index list (also for what the near plane may cut, or what is not all ahead), `HIDDEN`
/// for a skinned chunk neither eye can see any of (the player's own body, mostly). A rigid chunk is never left out: the
/// engine culls those by boxes made for it.
///
/// # Safety
/// `transform` is an engine instance, `pose` its joints' matrices.
#[inline]
unsafe fn choose(e: &Entry, bounds: &Bounds, levels: &[Level], s: &Snapshot, transform: *const u8, pose: Option<*const [f32; 12]>) -> u8 {
    let Some(p) = Placed::read(s, transform) else { return 0 };
    let plus = |a: &[f32; 3], b: &[f32; 3]| [a[0] + b[0], a[1] + b[1], a[2] + b[2]];
    let mut scale = p.scale;
    let allowed = if bounds.joints.is_empty() {
        let to = plus(&p.turn(&bounds.center), &p.from_eye);
        // its middle is nearer than the first level's error allows: so is its nearest point
        if f32::from_bits(e.finest.load(Relaxed)) * p.scale > s.lens.per_metre * dot(&s.lens.axes[2], &to) {
            return 0;
        }
        let reach = |u: &[f32; 3]| (0..3).map(|a| dot(&p.axes[a], u).abs() * bounds.half[a]).sum::<f32>();
        s.lens.allowed(&s.lens.extent(&to, dot(&bounds.half, &bounds.half).sqrt() * p.scale, reach), e.loose)
    } else {
        // a skeleton without its pose: nothing is known about where it is
        let Some(pose) = pose else { return 0 };
        let mut all = Extent::NONE;
        let mut outside = [[true; 5]; 2];
        let mut most = 0.0f32;
        for j in &bounds.joints {
            let m = core::ptr::read_unaligned(pose.add(j.joint as usize));
            let row = |r: usize| [m[4 * r], m[4 * r + 1], m[4 * r + 2]];
            let c: [f32; 3] = core::array::from_fn(|r| dot(&row(r), &j.center) + m[4 * r + 3]);
            let larger = stretch(&core::array::from_fn(|k| [m[k], m[4 + k], m[8 + k]]));
            most = most.max(larger);
            let radius = j.radius * larger * p.scale + e.loose;
            let c = p.turn(&c);
            if !(radius.is_finite() && c.iter().all(|v| v.is_finite())) {
                return 0;
            }
            all.add(s.lens.extent(&plus(&c, &p.from_eye), radius, |_| radius));
            let at = plus(&c, &p.at);
            for (eye, planes) in outside.iter_mut().zip(&s.planes) {
                for (out, q) in eye.iter_mut().zip(planes) {
                    *out &= dot(&[q[0], q[1], q[2]], &at) + q[3] + radius < 0.0;
                }
            }
            // Another joint makes nothing unseen that is seen, and allows no more: when neither can come of it any more the
            // rest are not asked. (Nearly always after a few of them: what has a skeleton is near.)
            let seen = s.cull == 0 || outside.iter().any(|eye| !eye.contains(&true));
            if seen && levels.first().is_none_or(|l| !(l.error * p.scale * most <= s.lens.allowed(&all, 0.0))) {
                return 0;
            }
        }
        if s.cull != 0 && outside.iter().all(|eye| eye.contains(&true)) {
            return HIDDEN;
        }
        scale *= most;
        s.lens.allowed(&all, 0.0)
    };
    if !(allowed > 0.0) {
        return 0;
    }
    levels.iter().take_while(|l| l.error * scale <= allowed).count() as u8
}

// ---- the batch: chosen before the engine sends it, taken by the draw it sends

/// Instances one after another with one level: a draw.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Run {
    first: u32,
    count: u32,
    level: u8,
}
/// One draw of the engine's: as many runs as its instances' order makes. (There is no limit to them: a level that was
/// chosen is the level that is drawn.)
struct Part {
    instances: u32,
    runs: Vec<Run>,
}
/// What the draws of a batch came to, for the totals.
#[derive(Clone, Copy, Default)]
struct Drawn {
    instances: u64,
    source: u64,
    drawn: u64,
    reduced: u64,
    hidden: u64,
}
struct Plan {
    /// A plan was made for the batch the engine is sending.
    open: bool,
    entry: *const Entry,
    frame: u64,
    /// The index buffer address and the index count of the engine's draw.
    index_va: u64,
    indices: u32,
    half: bool,
    parts: [Part; 2],
    part_count: usize,
    next: usize,
    /// One draw an instance (sub_1434ED6E0): their levels.
    singles: Vec<u8>,
    levels: Vec<u8>,
    skip: bool,
    drawn: Drawn,
    /// The packet is of the cohort frames.rs counts; it was counted as replaced.
    cohort: bool,
    counted: bool,
}
thread_local! {
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static PLAN: UnsafeCell<Plan> = const { UnsafeCell::new(Plan {
        open: false, entry: core::ptr::null(), frame: 0, index_va: 0, indices: 0, half: false,
        parts: [const { Part { instances: 0, runs: Vec::new() } }; 2],
        part_count: 0, next: 0, singles: Vec::new(), levels: Vec::new(), skip: false,
        drawn: Drawn { instances: 0, source: 0, drawn: 0, reduced: 0, hidden: 0 },
        cohort: false, counted: false,
    }) };
}
/// The view of a range of an entry's pool (service.rs).
#[inline]
fn pool_view(e: &Entry, first: u32, count: u32) -> D3D12_INDEX_BUFFER_VIEW {
    D3D12_INDEX_BUFFER_VIEW { BufferLocation: e.pool.load(Relaxed) + u64::from(first) * 2, SizeInBytes: count * 2, Format: DXGI_FORMAT_R16_UINT }
}

/// The stage of the main view's scene pass this thread records.
#[inline]
fn stage() -> Option<u32> {
    #[cfg(not(feature = "rust-build"))]
    return None;
    #[cfg(feature = "rust-build")]
    match crate::engine_single_pass::scene_stage() {
        Ok(stage) => Some(stage),
        Err(driver) => {
            if driver && super::mode() == MODE {
                add(STAT_OUTSIDE, 1);
            }
            None
        }
    }
}

type FlushBatch = unsafe extern "C" fn(*mut c_void, *const u64, usize, *mut c_void);
type SingleDraws = unsafe extern "C" fn(*const u8, *const u64, usize, usize, *mut c_void) -> i64;
type PersistentUpload = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i64;
pub const PERSISTENT_UPLOAD_RVA: usize = 0x34E_E170;
pub static PERSISTENT_UPLOAD_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// sub_1434EE170: an array of transforms queued for the persistent buffer (its pointer, capacity and count of numbers,
/// the first transform's index). Followed in every mode: the engine uploads each once.
///
/// # Safety
/// The engine's arguments.
pub unsafe extern "C" fn persistent_upload(renderer: *mut c_void, upload: *mut c_void) -> i64 {
    let original: PersistentUpload = core::mem::transmute(PERSISTENT_UPLOAD_ORIGINAL.load(Relaxed));
    let u = upload as *const u32;
    let data = core::ptr::read_unaligned(upload as *const *const u32);
    if !data.is_null() {
        engine::persistent_uploaded(data, core::ptr::read_unaligned(u.add(3)), core::ptr::read_unaligned(u.add(4)));
    }
    original(renderer, upload)
}

type PersistentGive = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u8;
type ViewBegins = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> i64;
pub const PERSISTENT_GIVE_RVA: usize = 0x34E_E2C0;
pub static PERSISTENT_GIVE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
pub const VIEW_BEGINS_RVA: usize = 0x354_D2B0;
pub static VIEW_BEGINS_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    static IN_VIEW: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}
/// sub_1434EE2C0: the queued transforms are copied into the persistent buffer by a command list.
///
/// # Safety
/// The engine's arguments.
pub unsafe extern "C" fn persistent_give(renderer: *mut c_void, list: *mut c_void) -> u8 {
    let original: PersistentGive = core::mem::transmute(PERSISTENT_GIVE_ORIGINAL.load(Relaxed));
    let r = original(renderer, list);
    engine::persistent_given(IN_VIEW.get());
    r
}
/// sub_14354D2B0: the node in front of a view's passes, which gives them the queue once more (the other caller is the one
/// that begins a frame, sub_1434EE470).
///
/// # Safety
/// The engine's arguments.
pub unsafe extern "C" fn view_begins(a: *mut c_void, b: *mut c_void, c: *mut c_void, d: *mut c_void) -> i64 {
    let original: ViewBegins = core::mem::transmute(VIEW_BEGINS_ORIGINAL.load(Relaxed));
    IN_VIEW.set(true);
    let r = original(a, b, c, d);
    IN_VIEW.set(false);
    r
}

pub const FLUSH_BATCH_RVA: usize = 0x34E_C880;
pub const SINGLE_DRAWS_RVA: usize = 0x34E_D6E0;
pub static FLUSH_BATCH_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
pub static SINGLE_DRAWS_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// The chunk's entry when this frame draws something of ours for it; an unknown chunk is requested. What its material does
/// in every pass is asked first: a chunk one pass of which has to stay as it is stays so in all.
#[inline]
unsafe fn entry_for(stage: u32, packet: u64, record: *const u8, s: &Snapshot) -> Option<(&'static Entry, &'static Bounds, &'static [Level])> {
    let verdict = if moving_ignored() { Verdict::Levels } else { contract::verdict(packet) };
    ledger::note_verdict(verdict as usize);
    if checking() {
        check_verdict(record, s.frame, verdict, packet);
    }
    if verdict == Verdict::Stock {
        return None;
    }
    let everything = CyberpunkVR_VirtualGeometryLodCheck.load(Relaxed) & 5 != 0;
    let known = if everything { None } else { table::seen(record, s.frame) };
    let e = match known {
        Some(e) => e?,
        None => {
            let e = look_up(stage, record, s, everything);
            if !everything {
                table::note(record, s.frame, e);
            }
            e?
        }
    };
    if e.broken.load(Relaxed) <= s.frame {
        return None;
    }
    let (bounds, levels) = e.drawn_in(s.frame)?;
    match verdict {
        Verdict::Levels => Some((e, bounds, levels)),
        // (a garment's levels say how far what pushes it may be off: vg_lod_chain.cpp; its passes do nothing else to it)
        Verdict::Hide if !bounds.joints.is_empty() => Some((e, bounds, if matches!(e.factory, 5 | 6) { levels } else { &[] })),
        _ => None,
    }
}
#[inline]
fn moving_ignored() -> bool {
    CyberpunkVR_VirtualGeometryLodCheck.load(Relaxed) & 8 != 0
}
unsafe fn look_up(stage: u32, record: *const u8, s: &Snapshot, everything: bool) -> Option<&'static Entry> {
    let c = engine::chunk(record)?;
    let binding = engine::binding(c.mesh, c.sub)?;
    let Some(e) = table::find(&c, binding, s.frame) else {
        #[cfg(feature = "rust-build")]
        service::request(&c, binding, s.frame);
        return None;
    };
    if e.used.load(Relaxed) != s.frame {
        e.used.store(s.frame, Relaxed);
    }
    if checking() {
        e.stages.fetch_or(1 << (stage & 63), Relaxed);
    }
    match e.drawn_in(s.frame) {
        // neither a level nor a skeleton that may be out of view
        Some((bounds, [])) if bounds.joints.is_empty() && !everything => None,
        Some(_) => Some(e),
        None => {
            if matches!(e.state.load(Relaxed), table::BUILDING | table::UPLOADING) {
                add(STAT_WAITING, 1);
            }
            if checking() {
                e.choices[14].fetch_add(1, Relaxed);
            }
            None
        }
    }
}
/// The engine's index list: what its draw will bind.
unsafe fn index_address(e: &Entry) -> Option<u64> {
    engine::buffer(e.index_buffer).map(|(va, _)| va + u64::from(e.index_offset))
}

/// A choice the frame made for another material of the same chunk and pose, which may have levels where this one has none.
#[inline]
fn known(level: u8, levels: &[Level]) -> u8 {
    if level != HIDDEN && usize::from(level) > levels.len() { 0 } else { level }
}
/// Chooses each instance's level and brings equal levels together (the staging copy belongs to this batch alone).
#[allow(clippy::too_many_arguments)]
unsafe fn arrange<const N: usize>(e: &Entry, bounds: &Bounds, levels: &[Level], s: &Snapshot, instances: *mut [u8; N], n: u32, movable: bool, chosen: &mut Vec<u8>, part: &mut Part) {
    chosen.clear();
    let mut histogram = [0u32; 32];
    for i in 0..n as usize {
        let instance = instances.add(i);
        let level = if N == 64 && bounds.pose != 0 {
            settled(e, s.frame, instance.cast(), || choose(e, bounds, levels, s, instance.cast(), engine::pose(instance.cast(), bounds.pose)))
        } else {
            choose(e, bounds, levels, s, instance.cast(), None)
        };
        let level = known(level, levels);
        histogram[level as usize] += 1;
        chosen.push(level);
        #[cfg(feature = "rust-build")]
        if CyberpunkVR_VirtualGeometryLodRaw.load(Relaxed) == 1 && N == 64 && bounds.pose != 0 {
            if let Some(pose) = engine::pose(instance.cast(), bounds.pose) {
                service::write_pose(e, bounds.pose, pose, s.frame);
            }
        }
        if checking() {
            check(e, s.frame, instances.add(i).cast(), level);
            e.choices[(level & 15) as usize].fetch_add(1, Relaxed);
        }
    }
    part.instances = n;
    part.runs.clear();
    let distinct = histogram.iter().filter(|&&h| h != 0).count();
    if distinct > 1 && movable && chosen.windows(2).any(|w| w[0] > w[1]) {
        let mut sorted: Vec<[u8; N]> = Vec::with_capacity(n as usize);
        for (level, _) in histogram.iter().enumerate().filter(|(_, &h)| h != 0) {
            sorted.extend((0..n as usize).filter(|&i| chosen[i] as usize == level).map(|i| *instances.add(i)));
        }
        core::ptr::copy_nonoverlapping(sorted.as_ptr(), instances, n as usize);
        chosen.sort_unstable();
    }
    let mut i = 0;
    while i < n as usize {
        let level = chosen[i];
        let mut end = i + 1;
        while end < n as usize && chosen[end] == level {
            end += 1;
        }
        part.runs.push(Run { first: i as u32, count: (end - i) as u32, level });
        i = end;
    }
}

/// sub_1434EC880: the collected instances of a chunk are uploaded and drawn.
///
/// # Safety
/// The engine's arguments.
pub unsafe extern "C" fn flush_batch(renderer: *mut c_void, packet: *const u64, unused: usize, batch: *mut c_void) {
    let original: FlushBatch = core::mem::transmute(FLUSH_BATCH_ORIGINAL.load(Relaxed));
    if super::groups::recording() {
        if Batch(batch).skinned().1 == 0 {
            return super::groups::flush(packet, Batch(batch), || original(renderer, packet, unused, batch));
        }
        super::groups::flush_mixed(packet);
    }
    if let Some(stage) = stage() {
        #[cfg(feature = "rust-build")]
        if super::flight::on() {
            note_flight(stage, packet, Batch(batch), false);
        }
        let timed = CyberpunkVR_VirtualGeometryLodCheck.load(Relaxed) & 2 != 0;
        let begin = if timed { cycles() } else { 0 };
        plan_batch(stage, packet, Batch(batch));
        if timed {
            let kind = if Batch(batch).skinned().1 != 0 { 2 } else { usize::from(*packet & engine::PACKET_PERSISTENT == 0) };
            count(&[(STAT_CYCLES + kind, cycles() - begin)], frame());
        }
    }
    #[cfg(feature = "rust-build")]
    if armed() && super::flight::on() {
        note_flight(u32::MAX, packet, Batch(batch), true);
    }
    original(renderer, packet, unused, batch);
    finish();
}
#[cfg(feature = "rust-build")]
unsafe fn note_flight(stage: u32, packet: *const u64, batch: Batch, planned: bool) {
    let ((plain, plain_count), (skinned, skinned_count)) = (batch.plain(), batch.skinned());
    let mut b = super::flight::Batch { stage, packet: [*packet, *packet.add(1)], plain: plain_count, skinned: skinned_count, planned, pose_bytes: engine::pose_bytes(), ..Default::default() };
    if !batch.record().is_null() {
        b.record = core::ptr::read_unaligned(batch.record().cast());
    }
    for i in 0..skinned_count {
        let last: [u32; 4] = core::ptr::read_unaligned(skinned.add(i as usize).cast::<u8>().add(48).cast());
        if last[0] % 16 != 0 || last[0] < 48 || last[0] >= b.pose_bytes {
            b.bad = Some((i, last));
            break;
        }
    }
    if skinned_count != 0 {
        b.first = core::ptr::read_unaligned(skinned.cast());
    } else if plain_count != 0 && *packet & engine::PACKET_PERSISTENT == 0 {
        b.first[..12].copy_from_slice(&core::ptr::read_unaligned::<[u32; 12]>(plain.cast()));
    }
    super::flight::batch(b);
}
/// The batch counts as asked for, whatever comes of it: its triangles as the engine would draw them.
unsafe fn requested(packet: *const u64, batch: Batch, instances: u32) {
    let record = batch.record();
    if record.is_null() || *record != 0 {
        return;
    }
    let half = engine::two_sided(record) && *packet.add(1) & engine::PACKET_HALF != 0;
    let source = u64::from(core::ptr::read_unaligned(record.add(32).cast::<u32>()) >> u32::from(half)) / 3 * u64::from(instances);
    ledger::note(Row::Requested, Sum { calls: 1, instances: u64::from(instances), source, drawn: source });
}
unsafe fn plan_batch(stage: u32, packet: *const u64, batch: Batch) {
    let ((plain, plain_count), (skinned, skinned_count)) = (batch.plain(), batch.skinned());
    super::groups::scene::counting(if super::groups::timing() { stage } else { u32::MAX });
    let Some(s) = hold(skinned_count != 0) else { return };
    if plain_count + skinned_count == 0 {
        return;
    }
    requested(packet, batch, plain_count + skinned_count);
    let Some((e, bounds, levels)) = entry_for(stage, *packet, batch.record(), &s) else { return };
    let persistent = *packet & engine::PACKET_PERSISTENT != 0;
    let mut persistent_buf: Vec<[u8; 48]> = Vec::new();
    let theirs = if persistent && plain_count != 0 {
        let word = *packet.add(1);
        // (written within this frame: the copy does not have it yet, and the engine draws this one as it is)
        if engine::persistent_written(word, plain_count) && !super::groups::late_ignored() {
            return;
        }
        persistent_buf.reserve(plain_count as usize);
        for i in 0..plain_count {
            let Some(w) = engine::persistent_words_of(word, i) else { return };
            // SAFETY: 12 u32 words = 48 bytes.
            persistent_buf.push(core::mem::transmute::<[u32; 12], [u8; 48]>(w));
        }
        persistent_buf.as_mut_ptr()
    } else {
        plain
    };
    PLAN.with(|p| {
        let p = &mut *p.get();
        begin_plan(p, e, s.frame, batch.record(), packet);
        if skinned_count != 0 {
            arrange(e, bounds, levels, &s, skinned, skinned_count, true, &mut p.levels, &mut p.parts[0]);
            p.part_count = 1;
        }
        if plain_count != 0 {
            let part = p.part_count;
            // (beside skinned ones in mode 7: another pass may draw them by their tree)
            let levels = if s.enabled == 2 { &[] } else { levels };
            arrange(e, bounds, levels, &s, theirs, plain_count, !persistent, &mut p.levels, &mut p.parts[part]);
            p.part_count += 1;
        }
        if skinned_count == 0 && checking() {
            let own = if persistent { Some(theirs.cast_const()) } else { (plain_count == 1).then_some(plain.cast_const()) };
            for (i, level) in p.levels.iter().enumerate().take(if own.is_some() { plain_count as usize } else { 0 }) {
                check_box(stage, e, bounds, own.unwrap_or(plain).add(i).cast(), persistent, *level, packet);
            }
        }
        if checking() {
            CyberpunkVR_VirtualGeometryLodStages[(s.frame as usize % STAGE_FRAMES) * 64 + (stage as usize & 63)].fetch_add(plain_count + skinned_count, Relaxed);
        }
        let skip = CyberpunkVR_VirtualGeometryLodSkip.load(Relaxed);
        p.skip = skip != 0 && skip == e.indices;
        arm(p, e, levels);
    });
}
fn begin_plan(p: &mut Plan, e: &Entry, frame: u64, record: *const u8, packet: *const u64) {
    p.open = true;
    p.entry = e;
    p.frame = frame;
    p.part_count = 0;
    p.next = 0;
    p.singles.clear();
    p.skip = false;
    p.drawn = Drawn::default();
    // SAFETY: as below.
    p.cohort = super::frames::on() && unsafe { super::groups::plan::plain(&[*packet, *packet.add(1)]) };
    p.counted = false;
    // SAFETY: the batch's record and packet.
    p.half = unsafe { engine::two_sided(record) && *packet.add(1) & engine::PACKET_HALF != 0 };
    p.indices = if p.half { e.indices >> 1 } else { e.indices };
}
/// sub_1434ED6E0: a packet's instances drawn one by one, each with its transform in the constants.
///
/// # Safety
/// The engine's arguments.
pub unsafe extern "C" fn single_draws(transforms: *const u8, packet: *const u64, a3: usize, a4: usize, batch: *mut c_void) -> i64 {
    let original: SingleDraws = core::mem::transmute(SINGLE_DRAWS_ORIGINAL.load(Relaxed));
    if let Some(stage) = stage() {
        plan_singles(stage, transforms, packet, Batch(batch));
    }
    let result = original(transforms, packet, a3, a4, batch);
    finish();
    result
}
unsafe fn plan_singles(stage: u32, transforms: *const u8, packet: *const u64, batch: Batch) {
    let n = (*packet.add(1) >> 18) as usize & 0x7FFF;
    super::groups::singles(stage, packet, transforms, n as u32);
    let Some(s) = hold(false) else { return };
    requested(packet, batch, n as u32);
    let Some((e, bounds, levels)) = entry_for(stage, *packet, batch.record(), &s) else { return };
    PLAN.with(|p| {
        let p = &mut *p.get();
        begin_plan(p, e, s.frame, batch.record(), packet);
        for i in 0..n {
            let level = choose(e, bounds, levels, &s, transforms.add(48 * i), None);
            if checking() {
                check(e, s.frame, transforms.add(48 * i), level);
            }
            p.singles.push(level);
        }
        arm(p, e, levels);
    });
}
/// The plan is made: from here on nothing in it changes. Armed when it differs from what the engine sends.
unsafe fn arm(p: &mut Plan, e: &Entry, levels: &[Level]) {
    let mut sum = Sum::default();
    let mut other = false;
    let mut run = |instances: u32, level: u8| {
        other |= level != 0;
        sum.instances += u64::from(instances);
        sum.source += u64::from(instances) * u64::from(p.indices / 3);
        sum.drawn += u64::from(instances) * u64::from(triangles(p.indices, p.half, level, levels));
    };
    for part in &p.parts[..p.part_count] {
        part.runs.iter().for_each(|r| run(r.count, r.level));
    }
    p.singles.iter().for_each(|&l| run(1, l));
    if !(other || p.skip) {
        return;
    }
    sum.calls = 1;
    ledger::note(Row::Planned, sum);
    match index_address(e) {
        Some(at) => {
            p.index_va = at;
            ARMED.with(|a| a.set(true));
        }
        None => refuse(p, sum),
    }
}
/// The triangles of one instance's draw.
fn triangles(indices: u32, half: bool, level: u8, levels: &[Level]) -> u32 {
    match level {
        0 => indices / 3,
        HIDDEN => 0,
        l => (levels[l as usize - 1].count >> u32::from(half)) / 3,
    }
}
fn disarm() {
    ARMED.with(|a| a.set(false));
}
/// A planned draw goes as the engine sends it. Another pass may have been drawn as planned: that is a fault, it is
/// counted, and from the next frame on the chunk is the engine's in all of them.
fn refuse(p: &Plan, sum: Sum) {
    ledger::note(Row::Refused, sum);
    // SAFETY: entries outlive the frame that found them.
    unsafe { (*p.entry).broken.fetch_min(p.frame + 1, Relaxed) };
}
/// The engine has sent the batch: what no draw was taken for went as the engine sent it.
fn finish() {
    disarm();
    PLAN.with(|p| {
        // SAFETY: this thread's plan.
        let p = unsafe { &mut *p.get() };
        if !core::mem::take(&mut p.open) {
            return;
        }
        let rest = if p.part_count == 0 { p.singles.len().saturating_sub(p.next) as u64 } else { p.parts[..p.part_count].iter().skip(p.next).map(|q| u64::from(q.instances)).sum() };
        let d = &mut p.drawn;
        d.instances += rest;
        d.source += rest * u64::from(p.indices / 3);
        d.drawn += rest * u64::from(p.indices / 3);
        count(
            &[
                (STAT_BATCHES, 1),
                (STAT_INSTANCES, d.instances),
                (STAT_SOURCE_TRIANGLES, d.source),
                (STAT_DRAWN_TRIANGLES, d.drawn),
                (STAT_REDUCED_INSTANCES, d.reduced),
                (STAT_HIDDEN, d.hidden),
            ],
            p.frame,
        );
    });
    if !super::groups::recording() {
        ledger::made();
    }
}

/// The time `take`n draws took, when it is counted.
#[cfg(feature = "rust-build")]
pub fn timed<T>(f: impl FnOnce() -> T) -> T {
    if CyberpunkVR_VirtualGeometryLodCheck.load(Relaxed) & 2 == 0 {
        return f();
    }
    let begin = cycles();
    let result = f();
    count(&[(STAT_CYCLES + 3, cycles() - begin)], frame());
    result
}
/// Whether the draw this thread sends may be one a plan was made for.
#[inline]
pub fn armed() -> bool {
    ARMED.with(Cell::get)
}
/// The draws that replace one of the engine's: the index view, the index count, the first instance and their number.
pub type Replacement = (D3D12_INDEX_BUFFER_VIEW, u32, u32, u32);

/// The planned replacement of this draw, to be written into `list`; false: it goes as it is.
///
/// The plan stands on the contract of the chunk's material. Here the pipeline itself is known (`motion`): one that moves
/// vertices by more than the levels were measured for has none of them drawn with it, whatever the table said.
pub fn take(list: usize, indices: u32, instances: u32, first_index: u32, view: &D3D12_INDEX_BUFFER_VIEW, motion: motion::Motion, out: &mut Vec<Replacement>) -> bool {
    out.clear();
    PLAN.with(|p| {
        // SAFETY: this thread's plan.
        let p = unsafe { &mut *p.get() };
        let single = [Run { first: 0, count: 1, level: p.singles.get(p.next).copied().unwrap_or(0) }];
        let part: Option<(u32, &[Run])> = if p.part_count == 0 { (p.next < p.singles.len()).then_some((1, &single)) } else { p.parts[..p.part_count].get(p.next).map(|q| (q.instances, &q.runs[..])) };
        let own = Sum { calls: 1, instances: u64::from(instances), source: u64::from(instances) * u64::from(indices / 3), drawn: u64::from(instances) * u64::from(indices / 3) };
        let fits = p.indices == indices && first_index == 0 && p.index_va == view.BufferLocation;
        let Some((_, runs)) = part.filter(|(n, _)| fits && *n == instances) else {
            add(STAT_PLAN_MISSED, 1);
            refuse(p, own);
            disarm();
            return false;
        };
        count(&[(STAT_MOTION + motion as usize, 1)], p.frame);
        let has = |hidden: bool| runs.iter().any(|r| r.level != 0 && (r.level == HIDDEN) == hidden);
        if !(p.skip || has(false) || has(true)) {
            // as the engine sends it
            p.drawn.instances += own.instances;
            p.drawn.source += own.source;
            p.drawn.drawn += own.drawn;
            p.next += 1;
            return false;
        }
        // SAFETY: entries outlive the frame that found them.
        let e = unsafe { &*p.entry };
        let allowed = if moving_ignored() { Verdict::Levels } else { Verdict::of(motion) };
        if !p.skip && ((has(false) && allowed < Verdict::Levels) || (has(true) && allowed < Verdict::Hide)) {
            refuse(p, own);
            p.drawn.instances += own.instances;
            p.drawn.source += own.source;
            p.drawn.drawn += own.drawn;
            p.next += 1;
            return false;
        }
        let levels = e.levels.get().map_or(&[][..], Vec::as_slice);
        let mut wrote = Sum { source: own.source, ..Default::default() };
        let d = &mut p.drawn;
        for r in runs.iter().filter(|_| !p.skip) {
            if r.level == HIDDEN {
                d.hidden += u64::from(r.count);
                continue;
            }
            let draw = match r.level.checked_sub(1).and_then(|l| levels.get(l as usize)) {
                Some(l) => {
                    d.reduced += u64::from(r.count);
                    let count = l.count >> u32::from(p.half);
                    (pool_view(e, l.first, count), count, r.first, r.count)
                }
                None => (*view, indices, r.first, r.count),
            };
            wrote.calls += 1;
            wrote.instances += u64::from(r.count);
            wrote.drawn += u64::from(r.count) * u64::from(draw.1 / 3);
            out.push(draw);
        }
        if p.cohort && has(false) {
            super::frames::add(super::frames::REPLACED, u32::from(!core::mem::replace(&mut p.counted, true)));
            super::frames::add(super::frames::REPLACED_TRIANGLES, own.source as u32);
        }
        d.instances += own.instances;
        d.source += own.source;
        d.drawn += wrote.drawn;
        p.next += 1;
        count(&[(STAT_DRAWS, wrote.calls)], p.frame);
        ledger::note(Row::Accepted, Sum { calls: 1, instances: own.instances, ..wrote });
        let _new = ledger::writing(list, p.frame);
        #[cfg(feature = "rust-build")]
        if _new {
            // SAFETY: the list this thread writes.
            unsafe { fences::mark(list) };
        }
        ledger::wrote(wrote);
        true
    })
}

/// A skinned instance's choices, the frame's first one for every pass: the pose it is made from is the animation's own
/// memory, which nothing keeps still while the frame is recorded. A place is of one frame at a time and written once in it;
/// whose place is another's goes through the lock.
#[repr(align(128))]
struct Settled {
    /// The frame (from bit 8 on), 1: being written, 2: there.
    state: AtomicU64,
    /// The entry's address, the instance's first 52 bytes.
    key: [AtomicU64; 8],
    level: AtomicU32,
}
const PLACES: usize = 4096;
static SETTLED: [Settled; PLACES] = [const { Settled { state: AtomicU64::new(0), key: [const { AtomicU64::new(0) }; 8], level: AtomicU32::new(0) } }; PLACES];
fn settle(key: &[u64; 8], frame: u64, choose: impl FnOnce() -> u8) -> u8 {
    const WRITING: u64 = 1;
    const THERE: u64 = 2;
    let h = key.iter().fold(0u64, |h, w| (h.rotate_left(23) ^ w).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let place = &SETTLED[(h >> 52) as usize % PLACES];
    let mut state = place.state.load(Acquire);
    if state >> 8 < frame && state & 0xFF != WRITING && place.state.compare_exchange(state, frame << 8 | WRITING, Acquire, Relaxed).is_ok() {
        for (to, w) in place.key.iter().zip(key) {
            to.store(*w, Relaxed);
        }
        let level = choose();
        place.level.store(u32::from(level), Relaxed);
        place.state.store(frame << 8 | THERE, Release);
        return level;
    }
    // (whoever writes it does so in a microsecond or two, and waits for nobody meanwhile)
    let mut turns = 0u32;
    state = place.state.load(Acquire); // (another thread may have been faster)
    while state & 0xFF == WRITING {
        turns += 1;
        if turns < 2000 { core::hint::spin_loop() } else { std::thread::yield_now() }
        state = place.state.load(Acquire);
    }
    if state == frame << 8 | THERE && place.key.iter().zip(key).all(|(k, w)| k.load(Relaxed) == *w) {
        let level = place.level.load(Relaxed) as u8;
        core::sync::atomic::fence(Acquire);
        if place.state.load(Relaxed) == state {
            return level;
        }
    }
    use cvr_host::fast::{fast_map, FastMap};
    use std::sync::{LazyLock, Mutex};
    static OTHERS: LazyLock<Mutex<(u64, FastMap<[u64; 8], u8>)>> = LazyLock::new(|| Mutex::new((0, fast_map())));
    let mut others = OTHERS.lock().unwrap_or_else(|e| e.into_inner());
    if others.0 > frame {
        return choose(); // (of a frame that is over)
    }
    if others.0 != frame {
        others.0 = frame;
        others.1.clear();
    }
    *others.1.entry(*key).or_insert_with(choose)
}
unsafe fn settled(e: &Entry, frame: u64, instance: *const [u8; 64], choose: impl FnOnce() -> u8) -> u8 {
    use super::groups::scene::{reuse, R_SKINNED, R_SKINNED_MADE};
    let at = instance.cast::<u64>();
    let mut key = [core::ptr::from_ref(e) as u64; 8];
    for (i, k) in key[1..].iter_mut().enumerate() {
        *k = core::ptr::read_unaligned(at.add(i));
    }
    key[7] &= 0xFFFF_FFFF; // (52 bytes are the instance's transform and its pose)
    reuse(R_SKINNED, 1);
    settle(&key, frame, || {
        reuse(R_SKINNED_MADE, 1);
        choose()
    })
}

/// The chunk's world box against the box the engine culls its proxy with: a chunk that sticks out is one whose place or
/// extent is misread here.
#[allow(clippy::too_many_arguments)]
unsafe fn check_box(stage: u32, e: &Entry, bounds: &Bounds, transform: *const u8, persistent: bool, chosen: u8, packet: *const u64) {
    let Some((proxy, theirs)) = engine::proxy_bounds(packet) else { return };
    let zero = Snapshot::default();
    let Some(p) = Placed::read(&zero, transform) else { return };
    let c = p.turn(&bounds.center);
    let mut out = 0.0f32;
    let mut ours = [0.0f32; 6];
    for a in 0..3 {
        let reach: f32 = (0..3).map(|k| p.axes[k][a].abs() * bounds.half[k]).sum();
        ours[a] = c[a] + p.at[a] - reach;
        ours[a + 3] = c[a] + p.at[a] + reach;
        out = out.max(theirs[a] - ours[a]).max(ours[a + 3] - theirs[a + 3]);
    }
    add(STAT_BOXES, 1);
    let hidden = chosen == HIDDEN;
    add(STAT_BOXES_PERSISTENT, u64::from(persistent));
    if out > 0.25 {
        add(STAT_BOXES_OUT, 1);
        static LINES: AtomicU32 = AtomicU32::new(0);
        if (hidden || out > 2.0) && LINES.fetch_add(1, Relaxed) < 400 {
            cvr_host::log!(
                "[vg-box] out {out:.2} hidden {hidden} stage {stage} vf {} flags {} lod {} mesh {:X} sub {} idx {} persistent {persistent} packet {:X} {:X} proxy {proxy:X} ours {ours:.2?} theirs {theirs:.2?} axes {:.2?} center {:.2?} half {:.2?}\n",
                e.factory, e.flags, e.lod_mask, e.mesh, e.sub, e.indices, *packet, *packet.add(1), p.axes, bounds.center, bounds.half
            );
        }
    }
}
/// A chunk drawn in one frame with packets whose contracts differ (two materials on the same triangles): counted, for one
/// of them may be drawn with fewer triangles and the other not.
unsafe fn check_verdict(record: *const u8, frame: u64, verdict: Verdict, packet: u64) {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    static SEEN: LazyLock<Mutex<(u64, HashMap<(usize, u16), (Verdict, u64)>)>> = LazyLock::new(Default::default);
    let Some(c) = engine::chunk(record) else { return };
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.0 != frame {
        *seen = (frame, HashMap::new());
    }
    let first = *seen.1.entry((c.mesh, c.sub)).or_insert((verdict, packet));
    if first.0 != verdict {
        ledger::note_verdict(3);
        static LINES: AtomicU32 = AtomicU32::new(0);
        if LINES.fetch_add(1, Relaxed) < 200 {
            let ((t0, f0, p0), (t1, f1, p1)) = (contract::stands_for(first.1), contract::stands_for(packet));
            cvr_host::log!("[vg-mixed] mesh {:X} sub {}: {:?} by template {t0:08X} factory {f0} pipeline {p0}, {verdict:?} by {t1:08X} factory {f1} pipeline {p1}\n", c.mesh, c.sub, first.0);
        }
    }
}
/// Compares this choice with the first one the frame made for the same chunk and transform.
unsafe fn check(e: &Entry, frame: u64, transform: *const u8, level: u8) {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    type Seen = (u64, HashMap<(usize, u16, [u8; 48]), u8>);
    static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(Default::default);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.0 != frame {
        if seen.0 > frame {
            add(STAT_LATE, 1);
            return;
        }
        *seen = (frame, HashMap::new());
    }
    let key = (e.mesh, e.sub, core::ptr::read_unaligned(transform.cast::<[u8; 48]>()));
    add(STAT_CHECKED, 1);
    if *seen.1.entry(key).or_insert(level) != level {
        add(STAT_INCONSISTENT, 1);
    }
}

const _: () = assert!(BINDING_BYTES == 144);

#[cfg(test)]
pub mod tests {
    use super::*;
    use table::Joint;

    /// Eyes at x = -+0.03 that look along +y, turned to the left and up, 90 degrees either way, for mode 7.
    pub fn seen(yaw: f32, pitch: f32, focal: f32, how: u32) -> Seen {
        seen_by([eye(-0.03, yaw, pitch, focal), eye(0.03, yaw, pitch, focal)]).seen(how)
    }

    /// The same eyes as a headset has them: each sees farther to its own side than to the other's, and farther down than up.
    pub fn seen_askew(yaw: f32, pitch: f32, how: u32) -> Seen {
        seen_by([(-0.03, 0.3), (0.03, -0.3)].map(|(x, aside)| askew(x, yaw, pitch, 1000.0, [aside, 0.15]))).seen(how)
    }
    /// An instance: rows of a rotation about z by `turn` with a scale, and its place in metres.
    fn instance(turn: f32, scale: f32, at: [f64; 3]) -> [u8; 48] {
        let (s, c) = turn.sin_cos();
        let axes = [[c * scale, -s * scale, 0.0], [s * scale, c * scale, 0.0], [0.0, 0.0, scale]];
        let mut words = [0u32; 12];
        for r in 0..3 {
            for k in 0..3 {
                words[4 * r + k] = axes[r][k].to_bits();
            }
            words[4 * r + 3] = ((at[r] * UNITS).round() as i32) as u32;
        }
        // SAFETY: plain numbers.
        unsafe { core::mem::transmute(words) }
    }
    /// An eye at x, 90 degrees either way, looking along +y turned by `yaw` (to the left) and `pitch`.
    fn eye(x: f64, yaw: f32, pitch: f32, focal: f32) -> Eye {
        askew(x, yaw, pitch, focal, [0.0; 2])
    }
    /// `aside`: how far the middle of the picture is from where the eye looks, of its half.
    fn askew(x: f64, yaw: f32, pitch: f32, focal: f32, aside: [f32; 2]) -> Eye {
        let ((sy, cy), (sp, cp)) = (yaw.sin_cos(), pitch.sin_cos());
        let (right, up, ahead) = ([cy, sy, 0.0], [sy * sp, -cy * sp, cp], [-sy * cp, cy * cp, sp]);
        // x right, y up, z ahead; row vectors
        let view = core::array::from_fn(|i| if i / 4 == 3 || i % 4 == 3 { f32::from(i == 15) } else { [right, up, ahead][i % 4][i / 4] });
        let projection = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, aside[0], aside[1], 0.0, 1.0, 0.0, 0.0, 0.05, 0.0];
        Eye::of([(x * UNITS) as i32, 0, 0], view, projection, [(focal * 2.0) as u32; 2]).unwrap()
    }
    fn seen_by(eyes: [Eye; 2]) -> Snapshot {
        let origin = eyes[0].at;
        let mut lens = Lens::between(&[0, 0, 0], &eyes).unwrap();
        lens.per_metre = 0.5 / eyes[0].focal.max(eyes[1].focal);
        Snapshot { frame: 1, enabled: 1, cull: 1, eye: [0, 0, 0], lens, origin, planes: core::array::from_fn(|e| eyes[e].planes(&origin)), at: core::array::from_fn(|e| core::array::from_fn(|i| ((i64::from(eyes[e].at[i]) - i64::from(origin[i])) as f64 / UNITS) as f32)), clip: core::array::from_fn(|e| eyes[e].clip(&origin)), gaze: [0.0; 4], books: Default::default() }
    }
    /// Eyes at x = -+0.03 looking along +y, 90 degrees either way, 1000 px a radian ahead, half a pixel allowed.
    fn frame() -> Snapshot {
        seen_by([eye(-0.03, 0.0, 0.0, 1000.0), eye(0.03, 0.0, 0.0, 1000.0)])
    }
    fn entry() -> Entry {
        Entry::for_test(2)
    }
    fn unit_box() -> Bounds {
        Bounds { center: [0.0; 3], half: [0.5; 3], joints: Vec::new(), pose: 0 }
    }
    fn levels() -> Vec<Level> {
        [0.001f32, 0.004, 0.02, 0.1].iter().map(|&error| Level { first: 0, count: 3, error }).collect()
    }
    fn pick(s: &Snapshot, at: [f64; 3], turn: f32, scale: f32) -> u8 {
        let i = instance(turn, scale, at);
        // SAFETY: an instance of this test's.
        unsafe { choose(&entry(), &unit_box(), &levels(), s, i.as_ptr(), None) }
    }

    /// What a level's error comes to on the pictures: the worst over the corners of the box, both eyes, every way.
    fn pixels_off(eyes: &[Eye; 2], axes: &[[f32; 3]; 3], at: [f64; 3], error: f32) -> f64 {
        let project = |e: &Eye, p: [f64; 3]| -> Option<[f64; 2]> {
            let r: [f64; 3] = core::array::from_fn(|k| p[k] - f64::from(e.at[k]) / UNITS);
            let on = |a: &[f32; 3]| (0..3).map(|k| r[k] * f64::from(a[k])).sum::<f64>();
            let (x, y, w) = (on(&e.axes[0]), on(&e.axes[1]), on(&e.axes[2]));
            (w > 0.05 && x.abs() <= w && y.abs() <= w).then(|| [x / w * f64::from(e.focal), y / w * f64::from(e.focal)])
        };
        let place = |l: [f64; 3]| -> [f64; 3] { core::array::from_fn(|r| at[r] + (0..3).map(|k| f64::from(axes[k][r]) * l[k]).sum::<f64>()) };
        let mut worst = 0.0f64;
        for i in 0..27 {
            let corner = [i % 3, i / 3 % 3, i / 9].map(|k| f64::from(k) * 0.5 - 0.5);
            for d in 0..26 {
                let way = [d % 3, d / 3 % 3, d / 9].map(|k| f64::from(k) - 1.0);
                let n = way.iter().map(|w| w * w).sum::<f64>().sqrt();
                if n == 0.0 {
                    continue;
                }
                let moved = core::array::from_fn(|k| corner[k] + way[k] / n * f64::from(error));
                for e in eyes {
                    if let (Some(a), Some(b)) = (project(e, place(corner)), project(e, place(moved))) {
                        worst = worst.max(((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt());
                    }
                }
            }
        }
        worst
    }

    #[test]
    fn a_pose_is_settled_once_a_frame_whoever_asks() {
        use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
        // more poses than places, asked for by eight threads in orders of their own, frame after frame; the answer is another
        // every time it is made
        const POSES: u64 = 6007; // (a prime: every order asks for all of them)
        static MADE: AtomicU32 = AtomicU32::new(0);
        for frame in 1 << 40..(1 << 40) + 4 {
            MADE.store(0, SeqCst);
            let ask = |thread: u64| -> Vec<u8> {
                let mut said = vec![0; POSES as usize];
                for i in 0..POSES {
                    let n = (i * (2 * thread + 1) + thread * 77) % POSES;
                    said[n as usize] = settle(&[n, 1, 2, 3, 4, 5, 6, 7], frame, || (MADE.fetch_add(1, SeqCst) % 251) as u8);
                }
                said
            };
            let all: Vec<Vec<u8>> = std::thread::scope(|s| (0..8).map(|t| s.spawn(move || ask(t * 5))).collect::<Vec<_>>().into_iter().map(|t| t.join().unwrap()).collect());
            assert!(all.windows(2).all(|w| w[0] == w[1]), "two answers for one pose");
            assert_eq!(MADE.load(SeqCst), POSES as u32, "made more than once");
        }
        // one bit of any word is another pose
        let key = [9u64, 1, 2, 3, 4, 5, 6, 7];
        assert_eq!(settle(&key, 1 << 41, || 3), 3);
        for i in 0..8 {
            let mut other = key;
            other[i] ^= 1 << 31;
            assert_eq!([settle(&other, 1 << 41, || 4), settle(&key, 1 << 41, || 5)], [4, 3]);
        }
    }

    #[test]
    fn an_eye_is_half_of_the_target_both_are_drawn_into() {
        assert_eq!(eye_size([2412, 1219], [2412, 1219], true), [1206, 1219]);
        assert_eq!(eye_size([2412, 1219], [1206, 1219], true), [1206, 1219], "halved already");
        assert_eq!(eye_size([1206, 1219], [1206, 1219], false), [1206, 1219], "one eye a target");
    }
    #[test]
    fn a_level_is_chosen_by_what_the_eyes_can_tell() {
        let s = frame();
        // half a pixel of 1000 px a radian is 0.0005 m a metre of depth from the box' face, less what the head may move
        assert_eq!(pick(&s, [0.0, 2.0, 0.0], 0.0, 1.0), 0);
        assert_eq!(pick(&s, [0.0, 3.2, 0.0], 0.0, 1.0), 1);
        assert_eq!(pick(&s, [0.0, 10.0, 0.0], 0.0, 1.0), 2);
        assert_eq!(pick(&s, [0.0, 300.0, 0.0], 0.0, 1.0), 4);
        // twice the size: twice the error, from its own face
        assert_eq!(pick(&s, [0.0, 5.0, 0.0], 0.0, 2.0), 0);
        assert_eq!(pick(&s, [0.0, 6.3, 0.0], 0.0, 2.0), 1);
        // around the eye, through the near plane, behind: the engine's own triangles
        assert_eq!(pick(&s, [0.0, 0.1, 0.0], 0.3, 1.0), 0);
        assert_eq!(pick(&s, [30.0, 0.4, 0.0], 0.0, 1.0), 0);
        assert_eq!(pick(&s, [0.0, -300.0, 0.0], 0.0, 1.0), 0);
        // nothing known of the camera
        assert_eq!(pick(&Snapshot { lens: Lens::NONE, ..s }, [0.0, 300.0, 0.0], 0.0, 1.0), 0);
    }

    #[test]
    fn no_eye_sees_a_level_by_more_than_was_asked_for() {
        let mut state = 11u32;
        let mut next = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            f64::from(state >> 8) / f64::from(1u32 << 24)
        };
        let (mut worst, mut levels_seen) = (0.0f64, [0u32; 5]);
        for _ in 0..12_000 {
            // eyes turned apart, the second one sharper than the first
            let (yaw, pitch, cant) = (next() as f32 * 6.0, next() as f32 - 0.5, next() as f32 * 0.15);
            let eyes = || [eye(-0.03, yaw + cant, pitch, 500.0), eye(0.03, yaw - cant, pitch, 500.0 + 900.0 * cant / 0.15)];
            let s = seen_by(eyes());
            // sheared, mirrored, stretched
            let axes: [[f32; 3]; 3] = core::array::from_fn(|_| core::array::from_fn(|_| (next() * 3.0 - 1.5) as f32));
            let far = 20.0 + 3000.0 * next().powi(4);
            let at = [(next() - 0.5) * far, (next() - 0.5) * far, (next() - 0.5) * 0.5 * far];
            let mut words = [0u32; 12];
            for r in 0..3 {
                for k in 0..3 {
                    words[4 * r + k] = axes[k][r].to_bits();
                }
                words[4 * r + 3] = ((at[r] * UNITS).round() as i32) as u32;
            }
            // SAFETY: an instance of this test's.
            let level = unsafe { choose(&entry(), &unit_box(), &levels(), &s, words.as_ptr().cast(), None) };
            levels_seen[level as usize] += 1;
            if level != 0 {
                let off = pixels_off(&eyes(), &axes, at, levels()[level as usize - 1].error);
                assert!(off <= 0.5, "level {level}: {off} px at {at:?} by {axes:?}");
                worst = worst.max(off);
            }
        }
        assert!(levels_seen.iter().all(|&n| n > 50) && worst > 0.35, "{levels_seen:?} {worst}");
    }

    #[test]
    fn the_first_look_changes_nothing() {
        let (s, bounds, levels) = (frame(), Bounds { center: [0.3, -0.2, 0.1], half: [0.5, 1.5, 0.2], joints: Vec::new(), pose: 0 }, levels());
        let (plain, quick) = (entry(), entry());
        quick.finest.store(levels[0].error.to_bits(), Relaxed);
        let mut state = 7u32;
        let mut next = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            f64::from(state >> 8) / f64::from(1u32 << 24)
        };
        let mut seen = [0u32; 2];
        for _ in 0..20_000 {
            let i = instance(next() as f32 * 6.0, 0.2 + 3.0 * next() as f32, [next() * 24.0 - 12.0, next() * 24.0 - 12.0, next() * 6.0 - 3.0]);
            // SAFETY: this test's instance.
            let (a, b) = unsafe { (choose(&plain, &bounds, &levels, &s, i.as_ptr(), None), choose(&quick, &bounds, &levels, &s, i.as_ptr(), None)) };
            assert_eq!(a, b);
            seen[usize::from(a != 0)] += 1;
        }
        assert!(seen.iter().all(|&n| n > 1000), "{seen:?}");
    }
    #[test]
    fn a_head_held_still_changes_no_level_and_one_that_moves_only_makes_them_finer_at_once() {
        let s = frame();
        let near = |x: f64, yaw: f32| [eye(x - 0.03, yaw, 0.0, 1000.0), eye(x + 0.03, yaw, 0.0, 1000.0)];
        assert!(s.lens.covers(&s.eye, &near(0.05, 0.02)), "a breath");
        assert!(!s.lens.covers(&s.eye, &near(0.12, 0.0)), "a step");
        assert!(!s.lens.covers(&s.eye, &near(0.0, 0.05)), "a look");
        assert!(!Lens::NONE.covers(&s.eye, &near(0.0, 0.0)));
        // the bound holds for every pose that is covered: what the held camera allows is right from all of them
        for (x, yaw) in [(0.07, 0.03), (-0.07, -0.03), (0.0, 0.034)] {
            let eyes = near(x, yaw);
            assert!(s.lens.covers(&s.eye, &eyes));
            for at in [[0.0, 3.2, 0.0], [6.0, 7.5, 1.0], [-9.0, 10.0, -3.0], [20.0, 25.0, 0.0]] {
                let level = pick(&s, at, 0.0, 1.0);
                if level != 0 {
                    let off = pixels_off(&eyes, &[[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], at, levels()[level as usize - 1].error);
                    assert!(off <= 0.5, "{off} px at {at:?} from {x} {yaw}");
                }
            }
        }
    }

    #[test]
    fn only_skeletons_neither_eye_sees_are_left_out() {
        let s = frame();
        assert_ne!(pick(&s, [0.0, -5.0, 0.0], 0.0, 1.0), HIDDEN, "a rigid chunk's material may move it anywhere");
        let bounds = Bounds { center: [0.0; 3], half: [0.5; 3], joints: vec![Joint { joint: 0, center: [0.0; 3], radius: 0.5 }], pose: 1 };
        let still: [f32; 12] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        let pick = |at: [f64; 3], scale: f32| {
            let i = instance(0.3, scale, at);
            // SAFETY: this test's instance and pose.
            unsafe { choose(&entry(), &bounds, &levels(), &s, i.as_ptr(), Some(&still)) }
        };
        assert_eq!(pick([0.0, -5.0, 0.0], 1.0), HIDDEN, "behind");
        assert_eq!(pick([30.0, 5.0, 0.0], 1.0), HIDDEN, "far to the right");
        assert_ne!(pick([0.0, 5.0, 0.0], 1.0), HIDDEN, "ahead");
        // every ball with a point in view stays, and most of the others go
        let mut state = 1u32;
        let mut next = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            f64::from(state >> 8) / f64::from(1u32 << 24)
        };
        let (mut unseen, mut hidden) = (0, 0);
        for _ in 0..20_000 {
            let at = [next() * 40.0 - 20.0, next() * 40.0 - 20.0, next() * 40.0 - 20.0];
            let scale = 0.2 + 4.0 * next() as f32;
            let seen = (0..64).any(|_| {
                let d = [next() - 0.5, next() - 0.5, next() - 0.5];
                let n = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(1e-6);
                let p: [f64; 3] = core::array::from_fn(|a| at[a] + d[a] / n * 0.5 * f64::from(scale));
                [-0.03, 0.03].iter().any(|x| p[1] > 0.0 && (p[0] - x).abs() < p[1] && p[2].abs() < p[1])
            });
            let gone = pick(at, scale) == HIDDEN;
            assert!(!(seen && gone), "{at:?} {scale}");
            unseen += u32::from(!seen);
            hidden += u32::from(gone);
        }
        assert!(hidden * 10 > unseen * 8, "{hidden} of {unseen}");
    }

    #[test]
    fn a_choice_outlives_no_levels() {
        let levels = levels();
        let n = levels.len() as u8;
        assert!(n != 0 && n < HIDDEN);
        assert_eq!([known(0, &levels), known(n, &levels), known(HIDDEN, &levels)], [0, n, HIDDEN]);
        assert_eq!([known(0, &[]), known(1, &[]), known(n, &[]), known(HIDDEN, &[])], [0, 0, 0, HIDDEN]);
    }
    #[test]
    fn a_skeleton_is_where_its_pose_puts_it() {
        let s = frame();
        let joint = |joint, x| Joint { joint, center: [x, 0.0, 0.0], radius: 0.2 };
        let bounds = Bounds { center: [0.0; 3], half: [0.5; 3], joints: vec![joint(0, -0.3), joint(1, 0.3)], pose: 2 };
        let stand: [f32; 12] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        let mut pose = [stand; 2];
        let i = instance(0.0, 1.0, [0.0, 9.0, 0.0]);
        // SAFETY: this test's instance and pose.
        let pick = |pose: Option<&[[f32; 12]; 2]>| unsafe { choose(&entry(), &bounds, &levels(), &s, i.as_ptr(), pose.map(|p| p.as_ptr())) };
        assert_eq!(pick(Some(&pose)), 2);
        // a joint that stretches what hangs on it stretches the error too
        let mut large = pose;
        large[1][0] = 2.0;
        assert_eq!(pick(Some(&large)), 1);
        large[1][0] = 9.0;
        assert_eq!(pick(Some(&large)), 0);
        assert_eq!(pick(None), 0, "without its pose: as it is");
        pose[1][7] = -8.0;
        assert_eq!(pick(Some(&pose)), 0, "one hand at the eye");
        pose[0][7] = -30.0;
        pose[1][7] = -30.0;
        assert_eq!(pick(Some(&pose)), HIDDEN, "both behind");
        pose[0][3] = f32::NAN;
        assert_eq!(pick(Some(&pose)), 0, "a pose that is no pose");
    }

    #[test]
    fn whichever_joint_is_asked_first_the_answer_is_the_same() {
        let s = frame();
        let mut state = 11u64;
        let mut next = || {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as f32 / (1u64 << 31) as f32
        };
        let mut found = [0; 16];
        for n in 0..6000 {
            // five joints around a place that is anywhere, or far ahead
            let place = if n % 2 == 0 { [next() * 8.0 - 4.0, next() * 8.0 - 4.0, next() * 4.0 - 2.0] } else { [next() * 4.0 - 2.0, 3.0 + next() * 60.0, next() * 2.0 - 1.0] };
            let mut pose = [[0.0f32; 12]; 5];
            for m in &mut pose {
                let larger = 0.8 + next();
                (m[0], m[5], m[10]) = (larger, larger, larger);
                (m[3], m[7], m[11]) = (place[0] + next() * 0.8 - 0.4, place[1] + next() * 0.8 - 0.4, place[2] + next() * 0.8 - 0.4);
            }
            let mut bounds = Bounds { center: [0.0; 3], half: [0.5; 3], joints: (0..5).map(|joint| Joint { joint, center: [0.0; 3], radius: 0.05 + next() * 0.2 }).collect(), pose: 5 };
            let i = instance(0.0, 1.0, [0.0; 3]);
            let mut answers = Vec::new();
            for _ in 0..5 {
                // SAFETY: this test's instance and pose.
                answers.push(unsafe { choose(&entry(), &bounds, &levels(), &s, i.as_ptr(), Some(pose.as_ptr())) });
                // SAFETY: as above.
                assert_eq!(unsafe { choose(&entry(), &bounds, &[], &s, i.as_ptr(), Some(pose.as_ptr())) }, if answers[0] == HIDDEN { HIDDEN } else { 0 });
                bounds.joints.rotate_left(1);
            }
            assert!(answers.iter().all(|a| *a == answers[0]), "{answers:?}");
            found[answers[0] as usize] += 1;
        }
        assert!([0, 1, 2, 3, HIDDEN as usize].iter().all(|k| found[*k] > 20), "{found:?}");
    }

    #[test]
    fn instances_are_sorted_with_their_levels() {
        let mut s = frame();
        s.cull = 1;
        let places = [[0.0, 2.0, 0.0], [0.0, 300.0, 0.0], [0.0, -5.0, 0.0], [0.0, 2.1, 0.0], [0.0, 9.0, 0.0], [1.0, 300.0, 0.0]];
        let mut instances = places.map(|p| instance(0.0, 1.0, p));
        let before = instances;
        let (mut chosen, mut part) = (Vec::new(), Part { instances: 0, runs: Vec::new() });
        // SAFETY: this test's instances.
        unsafe { arrange(&entry(), &unit_box(), &levels(), &s, instances.as_mut_ptr(), 6, true, &mut chosen, &mut part) };
        let runs: Vec<_> = part.runs.iter().map(|r| (r.level, r.first, r.count)).collect();
        assert_eq!(runs, [(0, 0, 3), (1, 3, 1), (4, 4, 2)]);
        assert_eq!(instances, [before[0], before[2], before[3], before[4], before[1], before[5]]);
        // a table that is not ours to sort: runs in its order
        let mut fixed = before;
        // SAFETY: as above.
        unsafe { arrange(&entry(), &unit_box(), &levels(), &s, fixed.as_mut_ptr(), 6, false, &mut chosen, &mut part) };
        assert_eq!(fixed, before);
        assert_eq!(part.runs.len(), 5);
    }

    // ---- the defects of docs/virtual-geometry-review-53086d6f.md: what has to come out instead (their failure in the
    // version before: build/vg-delivery/stage0/old-version-fails.log)

    static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    const STATS_ASKED: [usize; 3] = [STAT_SOURCE_TRIANGLES, STAT_DRAWN_TRIANGLES, STAT_REDUCED_INSTANCES];
    fn stats() -> [u64; 3] {
        // what this thread has counted goes into the totals with its next frame
        thread_local! { static FRAME: Cell<u64> = const { Cell::new(1 << 40) } }
        count(&[], FRAME.with(|f| f.replace(f.get() + 1)));
        STATS_ASKED.map(|s| CyberpunkVR_VirtualGeometryLodStats[s].load(Relaxed))
    }
    const OWN: D3D12_INDEX_BUFFER_VIEW = D3D12_INDEX_BUFFER_VIEW { BufferLocation: 65536, SizeInBytes: 60, Format: DXGI_FORMAT_R16_UINT };
    const METAL_BASE: u32 = 0xEC51_FC55;
    /// A chunk of 10 triangles with a level of one, its material's packets for two passes.
    struct Chunk10 {
        entry: Entry,
        packets: [u64; 2],
    }
    fn chunk10(first_number: usize, factory: u8, passes: [Option<motion::Motion>; 2]) -> Chunk10 {
        let mut entry = entry();
        entry.indices = 30;
        entry.levels.set(vec![Level { first: 8, count: 3, error: 0.001 }]).unwrap();
        entry.bounds.set(unit_box()).unwrap();
        for (i, shader) in passes.into_iter().enumerate() {
            contract::for_test(first_number + i, METAL_BASE, factory, shader);
        }
        Chunk10 { entry, packets: [first_number, first_number + 1].map(|n| (n as u64) << 45) }
    }
    /// One pass: the plan as `plan_batch` and `plan_singles` make it, the engine's draws through `take`, the end of the
    /// batch. What reached the list: triangles of an instance and instances.
    fn pass(c: &Chunk10, packet: u64, runs: &[Run], single: bool, bound: motion::Motion) -> Vec<(u32, u32)> {
        let mut record = [0u8; 64];
        record[32] = 30;
        let packet = [packet, 0];
        let instances = runs.iter().map(|r| r.count).sum();
        let mut out = Vec::new();
        if contract::verdict(packet[0]) == Verdict::Levels && c.entry.broken.load(Relaxed) > 1 {
            PLAN.with(|p| {
                // SAFETY: this thread's own plan.
                let p = unsafe { &mut *p.get() };
                begin_plan(p, &c.entry, 1, record.as_ptr(), packet.as_ptr());
                if single {
                    p.singles.extend(runs.iter().flat_map(|r| core::iter::repeat_n(r.level, r.count as usize)));
                } else {
                    p.part_count = 1;
                    p.parts[0].instances = instances;
                    p.parts[0].runs = runs.to_vec();
                }
                // (`arm` without the engine's table of buffers)
                p.index_va = OWN.BufferLocation;
                ARMED.with(|a| a.set(runs.iter().any(|r| r.level != 0)));
            });
        }
        let mut draws = Vec::new();
        for n in if single { vec![1; instances as usize] } else { vec![instances] } {
            if armed() && take(0x51, 30, n, 0, &OWN, bound, &mut draws) {
                out.extend(draws.iter().map(|d| (d.1 / 3, d.3)));
                assert!(draws.iter().all(|d| d.0.BufferLocation == OWN.BufferLocation || d.0.BufferLocation == 16));
            } else {
                out.push((10, n));
            }
        }
        finish();
        out
    }
    fn sent(draws: &[(u32, u32)]) -> u32 {
        draws.iter().map(|(t, n)| t * n).sum()
    }
    const REDUCED: [Run; 1] = [Run { first: 0, count: 1, level: 1 }];

    #[test]
    fn defect_counted_is_what_was_sent() {
        use motion::Motion::*;
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        for single in [false, true] {
            let before = stats();
            // two decisions that have nothing to do with each other, each about 10 triangles, both planned as 1: one goes
            // through, the pipeline of the other turns out to be another one
            let (a, b) = (chunk10(1800, 2, [Some(Plain); 2]), chunk10(1802, 2, [Some(Plain); 2]));
            let sent = sent(&pass(&a, a.packets[0], &REDUCED, single, Plain)) + sent(&pass(&b, b.packets[0], &REDUCED, single, Moved));
            assert_eq!(sent, 11);
            let after = stats();
            assert_eq!(core::array::from_fn::<_, 3, _>(|i| after[i] - before[i]), [20, 11, 1], "source, drawn, reduced (singles: {single})");
            assert_eq!((a.entry.broken.load(Relaxed), b.entry.broken.load(Relaxed)), (u64::MAX, 2), "the fault keeps its chunk from being planned for again");
        }
    }
    #[test]
    fn defect_linked_passes_are_one_decision() {
        use motion::Motion::*;
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let both = |c: &Chunk10, bound: [motion::Motion; 2]| -> [u32; 2] { core::array::from_fn(|i| sent(&pass(c, c.packets[i], &REDUCED, false, bound[i]))) };
        assert_eq!(both(&chunk10(1810, 2, [Some(Plain); 2]), [Plain; 2]), [1, 1], "compatible: both reduced");
        // a car: the first pass alone looks harmless, the second dents
        let before = stats();
        assert_eq!(both(&chunk10(1812, 23, [Some(Plain), Some(Dents)]), [Plain, Dents]), [10, 10], "neither reduced, from the first pass of the first frame on");
        assert_eq!(stats(), before, "nothing planned, nothing refused");
        // a template the table does not know; a shader that is not the game's
        let c = chunk10(1814, 2, [Some(Plain); 2]);
        contract::for_test(1814, 0x0BAD_0BAD, 2, Some(Plain));
        contract::for_test(1815, 0x0BAD_0BAD, 2, Some(Plain));
        assert_eq!(both(&c, [Plain; 2]), [10, 10]);
        // the second pass' pipeline has no code yet when the first is drawn: what the table says of it holds
        assert_eq!(both(&chunk10(1816, 23, [Some(Plain), None]), [Plain, Dents]), [10, 10]);
        assert_eq!(both(&chunk10(1818, 2, [Some(Plain), None]), [Plain; 2]), [1, 1]);
    }
    #[test]
    fn what_is_drawn_goes_through_the_books() {
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let row = |r: Row| ledger::books(|b| b.rows()[r as usize]);
        ledger::closed(0x51);
        ledger::reset(0x51);
        ledger::books(ledger::Books::new_epoch);
        let c = chunk10(1820, 2, [Some(motion::Motion::Plain); 2]);
        let runs = [Run { first: 0, count: 2, level: 1 }, Run { first: 2, count: 1, level: HIDDEN }, Run { first: 3, count: 4, level: 0 }];
        assert_eq!(pass(&c, c.packets[0], &runs, false, motion::Motion::Plain), [(1, 2), (10, 4)]);
        ledger::closed(0x51);
        let drawn = Sum { calls: 2, instances: 6, source: 70, drawn: 42 };
        assert_eq!((row(Row::Accepted), row(Row::Recorded)), (Sum { calls: 1, instances: 7, ..drawn }, drawn));
        assert_eq!([row(Row::Submitted), row(Row::Completed)], [Sum::default(); 2]);
        ledger::books(|b| b.executed(7, &[0x51], || Some(1)));
        assert_eq!([row(Row::Submitted), row(Row::Completed)], [drawn, Sum::default()]);
        ledger::reset(0x51);
        ledger::books(|b| b.poll(|_| 1));
        assert_eq!([row(Row::Completed), row(Row::Discarded)], [drawn, Sum::default()]);
    }

    /// The final level of every instance of a batch that may not be sorted, and what `check` was told.
    fn final_levels(instances: &mut [[u8; 48]]) -> (Vec<u8>, Vec<u8>) {
        let (mut told, mut part) = (Vec::new(), Part { instances: 0, runs: Vec::new() });
        // SAFETY: this test's instances.
        unsafe { arrange(&entry(), &unit_box(), &levels(), &frame(), instances.as_mut_ptr(), instances.len() as u32, false, &mut told, &mut part) };
        let mut last = Vec::new();
        for r in &part.runs {
            assert_eq!(r.first as usize, last.len(), "runs without gaps");
            last.extend(core::iter::repeat_n(r.level, r.count as usize));
        }
        (last, told)
    }
    #[test]
    fn defect_the_level_told_is_the_level_drawn() {
        for n in [0usize, 1, 15, 16, 17, 31, 32, 33, 200] {
            let row = |i: usize| instance(0.0, 1.0, [0.0, if i % 2 == 0 { 2.0 } else { 300.0 }, 0.0]);
            let mut all: Vec<_> = (0..n).map(row).collect();
            let (drawn, told) = final_levels(&mut all);
            assert_eq!(drawn, told, "{n} instances");
            assert_eq!(drawn.len(), n);
            assert!((0..n).all(|i| drawn[i] == if i % 2 == 0 { 0 } else { 4 }), "{n} instances");
            // another pass with the same instances in two batches
            if n > 9 {
                let (first, second) = all.split_at_mut(9);
                assert_eq!([final_levels(first).0, final_levels(second).0].concat(), drawn, "{n} as 9 and {}", n - 9);
            }
        }
    }
    #[test]
    fn defect_every_instance_reaches_the_list_with_its_level() {
        let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        let c = chunk10(1830, 2, [Some(motion::Motion::Plain); 2]);
        for n in [1u32, 15, 16, 17, 33] {
            let runs: Vec<_> = (0..n).map(|i| Run { first: i, count: 1, level: 1 - (i % 2) as u8 }).collect();
            let drawn = pass(&c, c.packets[0], &runs, false, motion::Motion::Plain);
            assert_eq!(drawn, (0..n).map(|i| if i % 2 == 0 { (1, 1) } else { (10, 1) }).collect::<Vec<_>>());
        }
    }
    #[test]
    fn defect_the_error_is_what_the_projection_makes_of_it() {
        let s = frame();
        // 4 mm at 7 m of depth, 1000 px a radian: 0.571 px, wherever at that depth it is
        let level = pick(&s, [6.9, 7.0, 0.0], 0.0, 1.0);
        let error = if level == 0 { 0.0 } else { levels()[level as usize - 1].error };
        assert!(1000.0 * error / 7.0 <= 0.5, "level {level}");
        assert_eq!(level, 1, "1 mm is fine there");
        // the second eye sharper than the first: it decides
        let sharp = seen_by([eye(-0.03, 0.0, 0.0, 1000.0), eye(0.03, 0.0, 0.0, 3000.0)]);
        assert_eq!((pick(&s, [0.0, 10.0, 0.0], 0.0, 1.0), pick(&sharp, [0.0, 10.0, 0.0], 0.0, 1.0)), (2, 1));
    }

    #[test]
    fn persistent_transforms_follow_the_uploads() {
        let place = [instance(0.1, 1.0, [1.0, 2.0, 3.0]), instance(0.2, 2.0, [4.0, 5.0, 6.0])];
        // SAFETY: two transforms.
        unsafe { engine::persistent_uploaded(place.as_ptr().cast(), 24, 70_000) };
        let word = 70_000u64 << 33 | 2 << 18;
        let at = engine::persistent_transforms(word, 2).unwrap();
        // SAFETY: inside the copy.
        assert_eq!(unsafe { [*at, *at.add(1)] }, place);
        assert!(engine::persistent_transforms(0x1_FFFFu64 << 33, 2).is_none(), "past the end");
        // SAFETY: the part past the end is dropped.
        unsafe { engine::persistent_uploaded(place.as_ptr().cast(), 24, 0x1_FFFF) };
        // written while a frame is drawn: the copy has it for the next one, and says so until then
        let counted = |i: usize| engine::CyberpunkVR_VirtualGeometryPersistent[i].load(Relaxed);
        engine::persistent_settle(true);
        assert!(engine::persistent_written(word, 2), "the engine may still write for this frame's draws");
        engine::persistent_given(false);
        assert!(engine::persistent_written(word, 2), "as a frame begins is not in front of the view's passes");
        engine::persistent_given(true);
        assert!(!engine::persistent_written(word, 2));
        assert_eq!((counted(2), counted(7)), (0, 0));
        // SAFETY: two transforms.
        unsafe { engine::persistent_uploaded(place.as_ptr().add(1).cast(), 12, 70_001) };
        assert_eq!((counted(2), counted(7)), (1, 0), "chosen by before, and not given to the GPU yet");
        assert!(engine::persistent_written(word, 2) && !engine::persistent_written(word, 1));
        assert!(!engine::persistent_written(70_002u64 << 33, 5) && !engine::persistent_written(0x1_FFFFu64 << 33, 9));
        // SAFETY: inside the copy.
        assert_eq!(unsafe { *at.add(1) }, place[1]);
        // SAFETY: two transforms.
        unsafe { engine::persistent_uploaded(place.as_ptr().cast(), 12, 70_001) };
        // SAFETY: inside the copy.
        assert_eq!(unsafe { *at.add(1) }, place[1], "not before the frame is over");
        engine::persistent_given(false);
        assert_eq!((counted(2), counted(7)), (2, 0), "the next frame's");
        engine::persistent_settle(true);
        engine::persistent_given(true);
        // SAFETY: inside the copy.
        assert_eq!(unsafe { *at.add(1) }, place[0], "the later one of the two");
        assert!(!engine::persistent_written(word, 2));
        // SAFETY: two transforms.
        unsafe { engine::persistent_uploaded(place.as_ptr().cast(), 12, 70_001) };
        engine::persistent_given(true);
        assert_eq!(counted(7), 1, "a second view gave it to the GPU after it had been chosen by: told");
        engine::persistent_settle(false);
        // nothing uploaded: a transform nothing is chosen by
        let empty = engine::persistent_transforms(90_000u64 << 33, 1).unwrap();
        // SAFETY: inside the copy.
        assert_eq!(unsafe { choose(&entry(), &unit_box(), &levels(), &frame(), empty.cast(), None) }, 0);
    }
}
