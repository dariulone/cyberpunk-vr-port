//! Stage 1: Engine-to-GPU Draw/Packet Scope Capture & Command List State Mirror.
//!
//! Instruments REDengine 2.51's verified entry points without using stale 2.5 code-table hashes:
//!   - `0x33F76D0` (pass driver, `node_features::cvr_nd_pass_driver`)
//!   - `0x34EF0C0` (render packets consumer, `single_pass_probes::render_packets_probe`)
//!   - `list_detours/observers.rs` (IA VB/IB/Topology, PSO, RootSig, Predication, Reset/Close)
//!   - `list_detours/draws.rs` (`draw_indexed`) and `single_pass.rs` (`broadcast_draw`)
//!
//! Tracks per-thread nested scope stacks in TLS and per-command-list binding generations,
//! and writes deterministic `mapping.jsonl` diagnostics when requested.

use crate::virtual_geometry::identity::DrawBindingSnapshot;
use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use cvr_host::fast::{fast_map, FastMap};
use std::sync::{LazyLock, Mutex};

const MAX_SCOPE_DEPTH: usize = 16;
/// About 12 frames of a scene: one that is whole, and the frames in which the single pass learns its stages again.
const MAX_MAPPING_SAMPLES: usize = 32768;

#[derive(Clone, Copy, Debug, Default)]
pub struct PacketScope {
    pub seq: u64,
    pub node_rva: u32,
    pub stage_id: u32,
    pub view_side: i32,
    pub span_begin: u64,
    pub span_end: u64,
    pub broadcast: bool,
}

struct ThreadScopeStack {
    depth: usize,
    frames: [PacketScope; MAX_SCOPE_DEPTH],
}

impl ThreadScopeStack {
    const fn new() -> Self {
        Self {
            depth: 0,
            frames: [PacketScope {
                seq: 0,
                node_rva: 0,
                stage_id: 0,
                view_side: 0,
                span_begin: 0,
                span_end: 0,
                broadcast: false,
            }; MAX_SCOPE_DEPTH],
        }
    }
}

thread_local! {
    static SCOPE_STACK: RefCell<ThreadScopeStack> = const { RefCell::new(ThreadScopeStack::new()) };
}

static NEXT_SPAN_SEQ: AtomicU64 = AtomicU64::new(1);

/// Enters a `0x34EF0C0` packet submission scope on the current render worker thread.
pub fn enter_packet_scope(
    node_rva: u32,
    stage_id: u32,
    view_side: i32,
    span_begin: u64,
    span_end: u64,
    broadcast: bool,
) -> u64 {
    let seq = NEXT_SPAN_SEQ.fetch_add(1, Relaxed);
    SCOPE_STACK.with(|s| {
        let mut s = s.borrow_mut();
        if s.depth < MAX_SCOPE_DEPTH {
            let idx = s.depth;
            s.frames[idx] = PacketScope {
                seq,
                node_rva,
                stage_id,
                view_side,
                span_begin,
                span_end,
                broadcast,
            };
            s.depth += 1;
        }
    });
    seq
}

/// Leaves the innermost `0x34EF0C0` packet scope on the current thread.
pub fn leave_packet_scope() {
    SCOPE_STACK.with(|s| {
        let mut s = s.borrow_mut();
        if s.depth > 0 {
            s.depth -= 1;
        }
    });
}

/// Returns the innermost active packet scope on this thread, if any.
pub fn current_packet_scope() -> Option<PacketScope> {
    SCOPE_STACK.with(|s| {
        let s = s.borrow();
        if s.depth > 0 {
            Some(s.frames[s.depth - 1])
        } else {
            None
        }
    })
}

/// Lightweight per-command-list IA & binding shadow needed for exact Stage 1 identity mapping.
#[derive(Clone, Copy, Debug, Default)]
pub struct ListBindingState {
    pub generation: u64,
    pub pso: usize,
    pub root_sig: usize,
    pub topology: i32,
    pub predication_active: bool,
    pub ib_gpu_va: u64,
    pub ib_size_bytes: u32,
    pub ib_format: u32,
    pub vb0_gpu_va: u64,
    pub vb0_size_bytes: u32,
    pub vb0_stride: u32,
    pub table0_gpu: u64,
    pub table18_gpu: u64,
    pub rtv_count: u32,
    pub has_dsv: bool,
}

static LIST_STATES: LazyLock<Mutex<FastMap<usize, ListBindingState>>> =
    LazyLock::new(|| Mutex::new(fast_map()));
static NEXT_LIST_GEN: AtomicU64 = AtomicU64::new(1);

fn with_list_state(list: usize, f: impl FnOnce(&mut ListBindingState)) {
    if list == 0 {
        return;
    }
    let mut map = LIST_STATES.lock().unwrap_or_else(|e| e.into_inner());
    let entry = map.entry(list).or_insert_with(|| ListBindingState {
        generation: NEXT_LIST_GEN.fetch_add(1, Relaxed),
        ..Default::default()
    });
    f(entry);
}

pub fn note_list_reset(list: usize) {
    let gen = NEXT_LIST_GEN.fetch_add(1, Relaxed);
    with_list_state(list, |s| {
        *s = ListBindingState {
            generation: gen,
            ..Default::default()
        };
    });
}

pub fn note_list_close(list: usize) {
    with_list_state(list, |s| {
        s.generation = NEXT_LIST_GEN.fetch_add(1, Relaxed);
    });
}

pub fn note_pso(list: usize, pso: usize) {
    with_list_state(list, |s| s.pso = pso);
}

pub fn note_root_sig(list: usize, root: usize) {
    with_list_state(list, |s| {
        s.root_sig = root;
        s.table0_gpu = 0;
        s.table18_gpu = 0;
    });
}

pub fn note_root_table(list: usize, index: u32, gpu_handle: u64) {
    if index == 0 || index == 18 {
        with_list_state(list, |s| {
            if index == 0 {
                s.table0_gpu = gpu_handle;
            } else {
                s.table18_gpu = gpu_handle;
            }
        });
    }
}

pub fn note_topology(list: usize, topology: i32) {
    with_list_state(list, |s| s.topology = topology);
}

pub fn note_predication(list: usize, active: bool) {
    with_list_state(list, |s| s.predication_active = active);
}

pub fn note_index_buffer(list: usize, gpu_va: u64, size_bytes: u32, format: u32) {
    with_list_state(list, |s| {
        s.ib_gpu_va = gpu_va;
        s.ib_size_bytes = size_bytes;
        s.ib_format = format;
    });
}

pub fn note_vertex_buffer0(list: usize, gpu_va: u64, size_bytes: u32, stride: u32) {
    with_list_state(list, |s| {
        s.vb0_gpu_va = gpu_va;
        s.vb0_size_bytes = size_bytes;
        s.vb0_stride = stride;
    });
}

pub fn snapshot_list(list: usize) -> ListBindingState {
    if list == 0 {
        return ListBindingState::default();
    }
    let map = LIST_STATES.lock().unwrap_or_else(|e| e.into_inner());
    map.get(&list).copied().unwrap_or_default()
}

pub fn clear_all_lists() {
    let mut map = LIST_STATES.lock().unwrap_or_else(|e| e.into_inner());
    map.clear();
}

/// Bounded ring of captured Stage 1 mapping records for `mapping.jsonl` export.
#[derive(Clone, Copy, Debug)]
pub struct MappingEntry {
    pub snap: DrawBindingSnapshot,
    pub mesh_content_hash: u64,
    pub instance_fp: u64,
    pub reject_code: u32,
}

struct MappingRing {
    capturing: bool,
    entries: Vec<MappingEntry>,
}

static MAPPING_RING: LazyLock<Mutex<MappingRing>> = LazyLock::new(|| {
    Mutex::new(MappingRing {
        capturing: false,
        entries: Vec::new(),
    })
});

static MAPPING_CAPTURING: AtomicBool = AtomicBool::new(false);

pub fn begin_mapping_capture() {
    let mut r = MAPPING_RING.lock().unwrap_or_else(|e| e.into_inner());
    r.entries.clear();
    r.capturing = true;
    MAPPING_CAPTURING.store(true, core::sync::atomic::Ordering::Release);
}

#[inline]
pub fn record_mapping(entry: MappingEntry) -> bool {
    if !MAPPING_CAPTURING.load(Relaxed) {
        return false;
    }
    let mut r = MAPPING_RING.lock().unwrap_or_else(|e| e.into_inner());
    if !r.capturing {
        return false;
    }
    if r.entries.len() < MAX_MAPPING_SAMPLES {
        r.entries.push(entry);
    }
    if r.entries.len() >= MAX_MAPPING_SAMPLES {
        r.capturing = false;
        MAPPING_CAPTURING.store(false, core::sync::atomic::Ordering::Release);
        return true; // buffer full -> ready to flush
    }
    false
}

pub fn drain_mapping_entries() -> Vec<MappingEntry> {
    MAPPING_CAPTURING.store(false, core::sync::atomic::Ordering::Release);
    let mut r = MAPPING_RING.lock().unwrap_or_else(|e| e.into_inner());
    r.capturing = false;
    core::mem::take(&mut r.entries)
}
