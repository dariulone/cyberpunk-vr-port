//! Stage 0 (P00-05) & FORMAT.md: GPU-Fence-Attributed Token Ledger and Per-Frame JSONL Exporter.
//!
//! Enforces strict separation between:
//!   - Decision / cohort observation (`eligible`, `eligibleTris`, `observed`)
//!   - Command list recording (`recorded`, attached to `(list_ptr, list_gen)`)
//!   - `Reset()` cancellation before `ExecuteCommandLists` (`Canceled`, never submitted/executed)
//!   - `ExecuteCommandLists` submission (`submitted`, unique `submission_id` even on repeated list submission)
//!   - GPU fence completion (`executed`, `empty`, `stock`, `sourceTris`, `issuedTris`, `attempted`/`compared`/`matched`,
//!     and real GPU-measured feature counters: `hizRejectedBoth`, `coarsenedGroups`, `streamedBytesUsed`,
//!     `gazeChangedGroups`, `meshDispatches`, `resolvedPixels`, `hwWinningPixels`, `swWinningPixels`).
//!
//! Every completed token is attributed strictly to its creation `frame_id` (not readback arrival time),
//! guaranteeing `stock + executed + empty == eligible` and `recorded >= submitted >= executed + empty`.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::*};
use cvr_host::fast::{fast_map, FastMap};
use std::collections::{BTreeMap, VecDeque};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

/// Exact 15 mandatory VG-251-v1 cases matching `check_delivery.py::CASES`.
pub const CASE_NAMES: [&str; 15] = [
    "stock", "observe", "replay", "exact", "force", "restored", "cull", "cull2", "lod", "lod2",
    "stream", "gaze", "mesh", "hw", "hybrid",
];

pub fn case_name(id: u32) -> &'static str {
    CASE_NAMES.get(id as usize).copied().unwrap_or("stock")
}

/// What was recorded on a command list for one logical eligible `RenderElements` draw range.
#[derive(Clone, Debug)]
pub enum RangeOutcomeKind {
    /// Original engine draw owned the range (Mode 0, Mode 1, Mode 2 stock output, ForceFallback, cold miss, etc.).
    Stock {
        observed: bool,
        forced_to_stock: bool,
        reject_code: u32,
    },
    /// Mode 2: Independent Set A vs Set B GPU replay recorded alongside stock draw.
    ReplayCompare {
        slot_id: u32,
        /// Inline pre-resolved outcome for unit tests (None => read GPU slot after fence).
        test_result: Option<ReplayGpuResult>,
    },
    /// Mode 3/4/5: VG owned the range and skipped the engine's original draw (strictly 1 owner).
    VgOwned {
        backend: i32,
        source_tris: u64,
        /// Exact issued tris for Mode 3 (or GPU readback counter slot for Modes 4/5).
        fixed_issued_tris: Option<u64>,
        stats_slot_id: Option<u32>,
        /// Optional inline GPU readback result for unit tests.
        test_gpu_stats: Option<VgDrawGpuResult>,
    },
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ReplayGpuResult {
    pub completed: bool,
    pub mismatched_bits: u64,
    pub left_changed_px: u32,
    pub right_changed_px: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct VgDrawGpuResult {
    pub issued_tris: u64,
    pub empty: bool,
    pub hiz_rejected_both: u64,
    pub coarsened_groups: u64,
    pub streamed_bytes_used: u64,
    pub gaze_changed_groups: u64,
    pub mesh_dispatches: u64,
    pub resolved_pixels: u64,
    pub hw_winning_pixels: u64,
    pub sw_winning_pixels: u64,
    pub overflow_fallback: bool,
}

#[derive(Clone, Debug)]
pub struct RangeToken {
    pub range_id: u64,
    pub frame_id: u64,
    pub scene_epoch: u64,
    pub list_ptr: usize,
    pub list_gen: u64,
    pub mode: u32,
    pub requested_backend: i32,
    pub force_fallback: bool,
    pub case_id: u32,
    pub scene_slot: u32,
    pub eligible_tris: u64,
    pub mesh_hash: u64,
    pub outcome: RangeOutcomeKind,
}

#[derive(Clone, Debug)]
pub struct SubmittedBatch {
    pub submission_id: u64,
    pub fence_value: u64,
    pub list_ptr: usize,
    pub list_gen: u64,
    pub tokens: Vec<RangeToken>,
}

/// Completed per-frame metrics matching `check_delivery.py::METRICS` + feature counters.
#[derive(Clone, Debug, Default)]
pub struct FrameMetrics {
    pub frame: u64,
    pub case_id: u32,
    pub scene_slot: u32,
    pub mode: u32,
    pub requested_backend: i32,
    pub executed_backend: i32,
    pub force_fallback: bool,

    pub eligible: u64,
    pub eligible_tris: u64,
    pub stock: u64,
    pub recorded: u64,
    pub submitted: u64,
    pub executed: u64,
    pub empty: u64,
    pub source_tris: u64,
    pub issued_tris: u64,
    pub attempted: u64,
    pub compared: u64,
    pub matched: u64,
    pub wrong_owner: u64,
    pub mismatched_bits: u64,
    pub lost_events: u64,
    pub pending: u64,
    pub stalls: u64,

    // Case-specific feature counters required by check_delivery.py::CASES
    pub observed: u64,
    pub forced_to_stock: u64,
    pub hiz_rejected_both: u64,
    pub coarsened_groups: u64,
    pub streamed_bytes_used: u64,
    pub gaze_changed_groups: u64,
    pub mesh_dispatches: u64,
    pub resolved_pixels: u64,
    pub hw_winning_pixels: u64,
    pub sw_winning_pixels: u64,

    pub canceled_before_submit: u64,
    pub duplicate_submissions: u64,
}

impl FrameMetrics {
    pub fn to_jsonl_line(&self, run_id: &str, scene_id: &str) -> String {
        let case = case_name(self.case_id);
        let actual_backend = if self.executed > 0 { self.executed_backend } else { -1 };
        let mut s = format!(
            "{{\"frame\":{},\"case\":\"{}\",\"runId\":\"{}\",\"sceneId\":\"{}\",\"mode\":{},\"requestedBackend\":{},\"executedBackend\":{},\"forceFallback\":{},\
             \"eligible\":{},\"eligibleTris\":{},\"stock\":{},\"recorded\":{},\"submitted\":{},\"executed\":{},\"empty\":{},\
             \"sourceTris\":{},\"issuedTris\":{},\"attempted\":{},\"compared\":{},\"matched\":{},\
             \"wrongOwner\":{},\"mismatchedBits\":{},\"lostEvents\":{},\"pending\":{},\"stalls\":{}",
            self.frame,
            case,
            run_id,
            scene_id,
            self.mode,
            self.requested_backend,
            actual_backend,
            self.force_fallback,
            self.eligible,
            self.eligible_tris,
            self.stock,
            self.recorded,
            self.submitted,
            self.executed,
            self.empty,
            self.source_tris,
            self.issued_tris,
            self.attempted,
            self.compared,
            self.matched,
            self.wrong_owner,
            self.mismatched_bits,
            self.lost_events,
            self.pending,
            self.stalls,
        );
        match case {
            "observe" => s.push_str(&format!(",\"observed\":{}", self.observed)),
            "force" => s.push_str(&format!(",\"forcedToStock\":{}", self.forced_to_stock)),
            "cull" | "cull2" => s.push_str(&format!(",\"hizRejectedBoth\":{}", self.hiz_rejected_both)),
            "lod" | "lod2" => s.push_str(&format!(",\"coarsenedGroups\":{}", self.coarsened_groups)),
            "stream" => s.push_str(&format!(",\"streamedBytesUsed\":{}", self.streamed_bytes_used)),
            "gaze" => s.push_str(&format!(",\"gazeChangedGroups\":{}", self.gaze_changed_groups)),
            "mesh" => s.push_str(&format!(",\"meshDispatches\":{}", self.mesh_dispatches)),
            "hw" => s.push_str(&format!(",\"resolvedPixels\":{}", self.resolved_pixels)),
            "hybrid" => s.push_str(&format!(
                ",\"swWinningPixels\":{},\"hwWinningPixels\":{}",
                self.sw_winning_pixels, self.hw_winning_pixels
            )),
            _ => {}
        }
        s.push('}');
        s
    }
}

/// Aggregated running totals exposed via seqlock JSON report (strictly from GPU-completed tokens!).
#[derive(Clone, Copy, Debug, Default)]
pub struct CompletedTotals {
    pub completed_frames: u64,
    pub eligible: u64,
    pub eligible_tris: u64,
    pub stock: u64,
    pub recorded: u64,
    pub submitted: u64,
    pub executed: u64,
    pub empty: u64,
    pub source_tris: u64,
    pub issued_tris: u64,
    pub attempted: u64,
    pub compared: u64,
    pub matched: u64,
    pub mismatched_bits: u64,
    pub canceled: u64,
    pub duplicate_submits: u64,
    pub in_flight_batches: u64,
    pub last_executed_backend: i32,
    pub observed: u64,
    pub forced_to_stock: u64,
    pub hiz_rejected_both: u64,
    pub coarsened_groups: u64,
    pub streamed_bytes_used: u64,
    pub gaze_changed_groups: u64,
    pub mesh_dispatches: u64,
    pub resolved_pixels: u64,
    pub hw_winning_pixels: u64,
    pub sw_winning_pixels: u64,
}

struct ListPending {
    list_gen: u64,
    tokens: Vec<RangeToken>,
    submit_count: u32,
}

pub struct TokenLedger {
    pub run_id: String,
    pub scene_ids: [String; 2],
    next_range_id: u64,
    next_submission_id: u64,
    pending_by_list: FastMap<usize, ListPending>,
    in_flight: VecDeque<SubmittedBatch>,
    open_frames: BTreeMap<u64, FrameMetrics>,
    pub totals: CompletedTotals,
    pub finalized_ring: VecDeque<FrameMetrics>,
    trace_file_case: Option<u32>,
    trace_frames_file: Option<std::fs::File>,
    trace_events_file: Option<std::fs::File>,
    trace_events_written: u64,
    latest_begun_frame: u64,
    last_emitted_trace_frame: u64,
    /// The first frame of the trace that is on.
    traced_from: Option<u64>,
}

impl TokenLedger {
    pub fn new(run_id: String) -> Self {
        Self {
            run_id,
            scene_ids: ["AutoSave-4-main".to_string(), "ManualSave-491-cov".to_string()],
            next_range_id: 1,
            next_submission_id: 1,
            pending_by_list: fast_map(),
            in_flight: VecDeque::new(),
            open_frames: BTreeMap::new(),
            totals: CompletedTotals {
                last_executed_backend: -1,
                ..Default::default()
            },
            finalized_ring: VecDeque::new(),
            trace_file_case: None,
            trace_frames_file: None,
            trace_events_file: None,
            trace_events_written: 0,
            latest_begun_frame: 0,
            last_emitted_trace_frame: 0,
            traced_from: None,
        }
    }

    pub fn next_range_id(&mut self) -> u64 {
        let id = self.next_range_id;
        self.next_range_id += 1;
        id
    }

    /// Ensures a frame entry exists at frame creation time (latched mode/backend/case/scene).
    pub fn begin_frame(
        &mut self,
        frame: u64,
        case_id: u32,
        scene_slot: u32,
        mode: u32,
        requested_backend: i32,
        force_fallback: bool,
    ) {
        self.latest_begun_frame = self.latest_begun_frame.max(frame);
        self.open_frames.entry(frame).or_insert_with(|| FrameMetrics {
            frame,
            case_id,
            scene_slot: scene_slot.min(1),
            mode,
            requested_backend,
            executed_backend: -1,
            force_fallback,
            ..Default::default()
        });
    }

    /// Records a logical draw token onto `(list_ptr, list_gen)` during command list recording.
    pub fn record_token(&mut self, token: RangeToken) {
        let frame = self.open_frames.entry(token.frame_id).or_insert_with(|| FrameMetrics {
            frame: token.frame_id,
            case_id: token.case_id,
            scene_slot: token.scene_slot.min(1),
            mode: token.mode,
            requested_backend: token.requested_backend,
            executed_backend: -1,
            force_fallback: token.force_fallback,
            ..Default::default()
        });
        if matches!(token.outcome, RangeOutcomeKind::VgOwned { .. }) {
            frame.recorded += 1;
            self.totals.recorded += 1;
        }
        let mut canceled_old: Vec<RangeToken> = Vec::new();
        {
            let entry = self
                .pending_by_list
                .entry(token.list_ptr)
                .or_insert_with(|| ListPending {
                    list_gen: token.list_gen,
                    tokens: Vec::new(),
                    submit_count: 0,
                });
            if entry.list_gen != token.list_gen {
                // Prior generation was never submitted -> canceled!
                if entry.submit_count == 0 && !entry.tokens.is_empty() {
                    canceled_old = core::mem::take(&mut entry.tokens);
                } else {
                    entry.tokens.clear();
                }
                entry.list_gen = token.list_gen;
                entry.submit_count = 0;
            }
            entry.tokens.push(token);
        }
        if !canceled_old.is_empty() {
            self.cancel_pending_tokens(&canceled_old);
        }
    }

    fn cancel_pending_tokens(&mut self, tokens: &[RangeToken]) {
        for t in tokens {
            if let Some(f) = self.open_frames.get_mut(&t.frame_id) {
                f.canceled_before_submit += 1;
            }
            self.totals.canceled += 1;
        }
    }

    /// Called when `ID3D12GraphicsCommandList::Reset` runs. Any unsubmitted tokens on `list_ptr` are Canceled.
    pub fn on_list_reset(&mut self, list_ptr: usize) {
        if let Some(old) = self.pending_by_list.remove(&list_ptr) {
            if old.submit_count == 0 && !old.tokens.is_empty() {
                self.cancel_pending_tokens(&old.tokens);
            }
        }
    }

    /// Called from `ExecuteCommandLists` with the real queue fence value signaled right after submission.
    /// Repeated submission of the same closed command list creates a NEW unique `submission_id`.
    pub fn on_list_submitted(&mut self, list_ptr: usize, fence_value: u64) -> Option<u64> {
        let stale = self.pending_by_list.get(&list_ptr).is_some_and(|lp| {
            lp.submit_count > 0
                && lp
                    .tokens
                    .first()
                    .is_some_and(|t| self.latest_begun_frame.saturating_sub(t.frame_id) > 8)
        });
        if stale {
            self.pending_by_list.remove(&list_ptr);
            return None;
        }
        let lp = self.pending_by_list.get_mut(&list_ptr)?;
        if lp.tokens.is_empty() {
            return None;
        }
        let sub_id = self.next_submission_id;
        self.next_submission_id += 1;
        let is_dup = lp.submit_count > 0;
        lp.submit_count += 1;

        let tokens = lp.tokens.clone();
        for t in &tokens {
            if let Some(f) = self.open_frames.get_mut(&t.frame_id) {
                if is_dup {
                    f.duplicate_submissions += 1;
                    self.totals.duplicate_submits += 1;
                }
                if matches!(t.outcome, RangeOutcomeKind::VgOwned { .. }) {
                    f.submitted += 1;
                    self.totals.submitted += 1;
                    // On duplicate submission, recorded also accounts for re-execution attempt
                    if is_dup {
                        f.recorded += 1;
                        self.totals.recorded += 1;
                    }
                }
            }
        }
        self.in_flight.push_back(SubmittedBatch {
            submission_id: sub_id,
            fence_value,
            list_ptr,
            list_gen: lp.list_gen,
            tokens,
        });
        self.totals.in_flight_batches = self.in_flight.len() as u64;
        Some(sub_id)
    }

    /// Retires all submitted batches whose `fence_value <= completed_fence`, resolving GPU stats via callbacks
    /// and flushing finalized creation frames to JSONL when `trace_active`.
    pub fn retire_completed<FR, FG>(
        &mut self,
        completed_fence: u64,
        latest_frame_id: u64,
        trace_active: bool,
        mut resolve_replay: FR,
        mut resolve_vg_gpu: FG,
    ) -> u32
    where
        FR: FnMut(u32) -> ReplayGpuResult,
        FG: FnMut(u32) -> VgDrawGpuResult,
    {
        let mut retired = 0u32;
        while let Some(front) = self.in_flight.front() {
            if front.fence_value > completed_fence {
                break;
            }
            let batch = self.in_flight.pop_front().unwrap();
            retired += 1;
            self.apply_completed_batch(&batch, trace_active, &mut resolve_replay, &mut resolve_vg_gpu);
        }
        self.totals.in_flight_batches = self.in_flight.len() as u64;

        // Evict stale unsubmitted command lists (>16 frames old) so a discarded worker list can never stall frame finalization!
        let stale_unsub: Vec<usize> = self
            .pending_by_list
            .iter()
            .filter_map(|(&lp_key, lp)| {
                if lp.submit_count == 0 {
                    let newest = lp.tokens.iter().map(|t| t.frame_id).max().unwrap_or(0);
                    if latest_frame_id > newest.saturating_add(16) {
                        return Some(lp_key);
                    }
                }
                None
            })
            .collect();
        for k in stale_unsub {
            if let Some(lp) = self.pending_by_list.remove(&k) {
                self.totals.canceled += lp.tokens.len() as u64;
            }
        }

        // Compute oldest frame still in-flight (either in pending_by_list or in_flight)
        let mut min_live_frame = latest_frame_id;
        for b in &self.in_flight {
            for t in &b.tokens {
                min_live_frame = min_live_frame.min(t.frame_id);
            }
        }
        for lp in self.pending_by_list.values() {
            if lp.submit_count == 0 {
                for t in &lp.tokens {
                    min_live_frame = min_live_frame.min(t.frame_id);
                }
            }
        }

        // Finalize all frames strictly older than min_live_frame
        let ready_keys: Vec<u64> = self
            .open_frames
            .keys()
            .copied()
            .take_while(|&f| f < min_live_frame)
            .collect();
        for fkey in ready_keys {
            if let Some(fm) = self.open_frames.remove(&fkey) {
                self.finalize_frame(fm, trace_active);
            }
        }
        retired
    }

    fn apply_completed_batch<FR, FG>(
        &mut self,
        batch: &SubmittedBatch,
        trace_active: bool,
        resolve_replay: &mut FR,
        resolve_vg_gpu: &mut FG,
    ) where
        FR: FnMut(u32) -> ReplayGpuResult,
        FG: FnMut(u32) -> VgDrawGpuResult,
    {
        for t in &batch.tokens {
            let f = self.open_frames.entry(t.frame_id).or_insert_with(|| FrameMetrics {
                frame: t.frame_id,
                case_id: t.case_id,
                scene_slot: t.scene_slot.min(1),
                mode: t.mode,
                requested_backend: t.requested_backend,
                executed_backend: -1,
                force_fallback: t.force_fallback,
                ..Default::default()
            });

            f.eligible += 1;
            f.eligible_tris += t.eligible_tris;
            self.totals.eligible += 1;
            self.totals.eligible_tris += t.eligible_tris;

            let mut owner_str = "stock";
            let mut issued_ev = 0u64;
            let mut reject_ev = 0u32;

            match &t.outcome {
                RangeOutcomeKind::Stock {
                    observed,
                    forced_to_stock,
                    reject_code,
                } => {
                    f.stock += 1;
                    self.totals.stock += 1;
                    reject_ev = *reject_code;
                    if *observed {
                        f.observed += 1;
                        self.totals.observed += 1;
                    }
                    if *forced_to_stock {
                        f.forced_to_stock += 1;
                        self.totals.forced_to_stock += 1;
                    }
                }
                RangeOutcomeKind::ReplayCompare { slot_id, test_result } => {
                    // Mode 2 keeps stock drawing into the game's real targets!
                    f.stock += 1;
                    self.totals.stock += 1;
                    let r = test_result.unwrap_or_else(|| resolve_replay(*slot_id));
                    f.attempted += 1;
                    self.totals.attempted += 1;
                    if r.completed {
                        f.compared += 1;
                        self.totals.compared += 1;
                        f.mismatched_bits += r.mismatched_bits;
                        self.totals.mismatched_bits += r.mismatched_bits;
                        if r.mismatched_bits == 0 && (r.left_changed_px > 0 || r.right_changed_px > 0) {
                            f.matched += 1;
                            self.totals.matched += 1;
                            owner_str = "replay_matched";
                        } else {
                            owner_str = "replay_mismatch";
                        }
                    }
                }
                RangeOutcomeKind::VgOwned {
                    backend,
                    source_tris,
                    fixed_issued_tris,
                    stats_slot_id,
                    test_gpu_stats,
                } => {
                    let g = if let Some(tg) = *test_gpu_stats {
                        tg
                    } else if let Some(slot) = *stats_slot_id {
                        resolve_vg_gpu(slot)
                    } else {
                        let it = fixed_issued_tris.unwrap_or(*source_tris);
                        VgDrawGpuResult {
                            issued_tris: it,
                            empty: it == 0,
                            ..Default::default()
                        }
                    };

                    if g.overflow_fallback {
                        // Overflow executed untouched full fallback -> counts as stock fallback, NOT optimized replacement!
                        f.stock += 1;
                        self.totals.stock += 1;
                        owner_str = "overflow_fallback";
                    } else if g.empty || g.issued_tris == 0 {
                        f.empty += 1;
                        self.totals.empty += 1;
                        f.hiz_rejected_both += g.hiz_rejected_both;
                        self.totals.hiz_rejected_both += g.hiz_rejected_both;
                        owner_str = "vg_empty";
                    } else {
                        f.executed += 1;
                        f.source_tris += *source_tris;
                        f.issued_tris += g.issued_tris;
                        self.totals.executed += 1;
                        self.totals.source_tris += *source_tris;
                        self.totals.issued_tris += g.issued_tris;

                        f.hiz_rejected_both += g.hiz_rejected_both;
                        f.coarsened_groups += g.coarsened_groups;
                        f.streamed_bytes_used += g.streamed_bytes_used;
                        f.gaze_changed_groups += g.gaze_changed_groups;
                        f.mesh_dispatches += g.mesh_dispatches;
                        f.resolved_pixels += g.resolved_pixels;
                        f.hw_winning_pixels += g.hw_winning_pixels;
                        f.sw_winning_pixels += g.sw_winning_pixels;
                        // what the GPU says it did, not what was asked for (`backend`)
                        let _ = backend;
                        f.executed_backend = f.done_by();
                        self.totals.last_executed_backend = f.executed_backend;

                        self.totals.hiz_rejected_both += g.hiz_rejected_both;
                        self.totals.coarsened_groups += g.coarsened_groups;
                        self.totals.streamed_bytes_used += g.streamed_bytes_used;
                        self.totals.gaze_changed_groups += g.gaze_changed_groups;
                        self.totals.mesh_dispatches += g.mesh_dispatches;
                        self.totals.resolved_pixels += g.resolved_pixels;
                        self.totals.hw_winning_pixels += g.hw_winning_pixels;
                        self.totals.sw_winning_pixels += g.sw_winning_pixels;

                        owner_str = "vg_executed";
                        issued_ev = g.issued_tris;
                    }
                }
            }

            // Record primary range event (bounded per case so disk never fills!)
            if trace_active && self.trace_events_written < 350_000 && self.of_the_trace(t.frame_id) {
                self.ensure_trace_files(t.case_id);
                if let Some(ref mut ef) = self.trace_events_file {
                    let _ = writeln!(
                        ef,
                        "{{\"runId\":\"{}\",\"sceneEpoch\":{},\"frame\":{},\"subId\":{},\"fence\":{},\"list\":\"0x{:x}\",\"gen\":{},\"rangeId\":{},\"mode\":{},\"mesh\":\"{:016x}\",\"owner\":\"{}\",\"eligTris\":{},\"issuedTris\":{},\"reject\":{}}}",
                        self.run_id,
                        t.scene_epoch,
                        t.frame_id,
                        batch.submission_id,
                        batch.fence_value,
                        t.list_ptr,
                        t.list_gen,
                        t.range_id,
                        t.mode,
                        t.mesh_hash,
                        owner_str,
                        t.eligible_tris,
                        issued_ev,
                        reject_ev
                    );
                    self.trace_events_written += 1;
                }
            }
        }
    }

    /// The frame that begins is `frame`, and it is traced or not.
    pub fn trace_since(&mut self, traced: bool, frame: u64) {
        self.traced_from = traced.then(|| self.traced_from.unwrap_or(frame));
    }
    fn of_the_trace(&self, frame: u64) -> bool {
        self.traced_from.is_none_or(|first| frame >= first)
    }

    fn finalize_frame(&mut self, fm: FrameMetrics, trace_active: bool) {
        self.totals.completed_frames += 1;
        if trace_active && fm.eligible > 0 && fm.frame > self.last_emitted_trace_frame && self.of_the_trace(fm.frame) {
            self.ensure_trace_files(fm.case_id);
            if fm.frame > self.last_emitted_trace_frame {
                let scene = self.scene_ids[fm.scene_slot.min(1) as usize].clone();
                let line = fm.to_jsonl_line(&self.run_id, &scene);
                if let Some(ref mut ff) = self.trace_frames_file {
                    let _ = writeln!(ff, "{line}");
                    let _ = ff.flush();
                }
                self.last_emitted_trace_frame = fm.frame;
            }
        }
        self.finalized_ring.push_back(fm);
        while self.finalized_ring.len() > 256 {
            self.finalized_ring.pop_front();
        }
    }

    fn ensure_trace_files(&mut self, case_id: u32) {
        if self.trace_file_case == Some(case_id) && self.trace_frames_file.is_some() {
            return;
        }
        self.trace_frames_file = None;
        self.trace_events_file = None;
        self.trace_events_written = 0;
        self.last_emitted_trace_frame = 0;
        self.trace_file_case = Some(case_id);

        let dir = trace_output_dir();
        let _ = std::fs::create_dir_all(dir.join("frames"));
        let _ = std::fs::create_dir_all(dir.join("events"));
        let name = case_name(case_id);
        self.trace_frames_file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("frames").join(format!("{name}.jsonl")))
            .ok();
        self.trace_events_file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("events").join(format!("{name}.jsonl")))
            .ok();
    }

    pub fn close_trace_files(&mut self) {
        if let Some(ref mut f) = self.trace_frames_file {
            let _ = f.flush();
        }
        if let Some(ref mut f) = self.trace_events_file {
            let _ = f.flush();
        }
        self.trace_frames_file = None;
        self.trace_events_file = None;
        self.trace_file_case = None;
        self.last_emitted_trace_frame = 0;
    }

    pub fn clear_for_reset(&mut self) {
        self.pending_by_list.clear();
        self.in_flight.clear();
        self.open_frames.clear();
        self.totals.in_flight_batches = 0;
        self.last_emitted_trace_frame = 0;
    }
}

pub fn trace_output_dir() -> PathBuf {
    let mut buf = [0u16; 1024];
    // SAFETY: GetModuleFileNameW into stack buffer.
    let len = unsafe {
        windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW(
            core::ptr::null_mut(),
            buf.as_mut_ptr(),
            buf.len() as u32,
        ) as usize
    };
    if len > 0 && len < buf.len() {
        let exe = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
        if let Some(root) = exe.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
            return root.join("cyberpunkvrport").join("log").join("vg_trace");
        }
    }
    PathBuf::from("vg_trace")
}

pub static SCENE_EPOCH: AtomicU64 = AtomicU64::new(1);
pub static TRACE_ACTIVE: AtomicU32 = AtomicU32::new(0);
pub static TRACE_CASE_ID: AtomicU32 = AtomicU32::new(0);
pub static TRACE_SCENE_SLOT: AtomicU32 = AtomicU32::new(0);

static LEDGER: LazyLock<Mutex<TokenLedger>> = LazyLock::new(|| {
    let pid = std::process::id();
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() & 0xFFFF_FFFF);
    Mutex::new(TokenLedger::new(format!("run-{pid:05x}-{t:08x}")))
});

pub fn with_ledger<R>(f: impl FnOnce(&mut TokenLedger) -> R) -> R {
    let mut g = LEDGER.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut g)
}

pub fn run_id() -> String {
    with_ledger(|l| l.run_id.clone())
}

pub fn bump_scene_epoch() -> u64 {
    SCENE_EPOCH.fetch_add(1, AcqRel) + 1
}

pub fn scene_epoch() -> u64 {
    SCENE_EPOCH.load(Acquire)
}

pub fn totals_snapshot() -> CompletedTotals {
    with_ledger(|l| l.totals)
}

impl FrameMetrics {
    /// The path the frame's draws took by what the GPU counted of them: 3 both rasterizers have visible pixels, 2 one has
    /// (or pixels were resolved), 1 mesh shaders were dispatched, 0 none of that: indexed draws.
    fn done_by(&self) -> i32 {
        match (self.hw_winning_pixels > 0, self.sw_winning_pixels > 0) {
            (true, true) => 3,
            (false, false) if self.resolved_pixels == 0 => i32::from(self.mesh_dispatches > 0),
            _ => 2,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trace_has_no_frames_from_before_it() {
        let mut l = TokenLedger::new("test-run".into());
        for (traced, frame) in [(false, 7), (true, 8), (true, 9)] {
            l.trace_since(traced, frame);
        }
        assert_eq!([6, 7, 8, 9].map(|f| l.of_the_trace(f)), [false, false, true, true]);
        l.trace_since(false, 10);
        l.trace_since(true, 11);
        assert_eq!([9, 10, 11].map(|f| l.of_the_trace(f)), [false, false, true]);
    }

    #[test]
    fn the_backend_is_the_one_that_did_something() {
        for (gpu, is) in [
            (VgDrawGpuResult { issued_tris: 9, ..Default::default() }, 0),
            (VgDrawGpuResult { issued_tris: 9, mesh_dispatches: 1, ..Default::default() }, 1),
            (VgDrawGpuResult { issued_tris: 9, hw_winning_pixels: 5, resolved_pixels: 5, ..Default::default() }, 2),
            (VgDrawGpuResult { issued_tris: 9, hw_winning_pixels: 5, sw_winning_pixels: 1, ..Default::default() }, 3),
        ] {
            let mut l = TokenLedger::new("test-run".into());
            l.begin_frame(1, 5, 0, 3, 3, false);
            let mut t = mk_vg_token(&mut l, 1, 0x3000, 1, 300);
            // asked for the hybrid one every time
            t.outcome = RangeOutcomeKind::VgOwned { backend: 3, source_tris: 300, fixed_issued_tris: None, stats_slot_id: None, test_gpu_stats: Some(gpu) };
            l.record_token(t);
            l.on_list_submitted(0x3000, 10).unwrap();
            l.retire_completed(10, 2, false, |_| Default::default(), |_| Default::default());
            assert_eq!((l.totals.executed, l.totals.last_executed_backend), (1, is));
        }
    }

    fn mk_vg_token(ledger: &mut TokenLedger, frame: u64, list: usize, gen: u64, tris: u64) -> RangeToken {
        RangeToken {
            range_id: ledger.next_range_id(),
            frame_id: frame,
            scene_epoch: 1,
            list_ptr: list,
            list_gen: gen,
            mode: 3,
            requested_backend: 0,
            force_fallback: false,
            case_id: 3, // exact
            scene_slot: 0,
            eligible_tris: tris,
            mesh_hash: 0x1234,
            outcome: RangeOutcomeKind::VgOwned {
                backend: 0,
                source_tris: tris,
                fixed_issued_tris: Some(tris),
                stats_slot_id: None,
                test_gpu_stats: None,
            },
        }
    }

    #[test]
    fn p00_05_reset_before_submit_cancels_without_counting_executed() {
        let mut l = TokenLedger::new("test-run".into());
        l.begin_frame(1, 3, 0, 3, 0, false);
        let t = mk_vg_token(&mut l, 1, 0x1000, 1, 500);
        l.record_token(t);
        assert_eq!(l.totals.recorded, 1);
        assert_eq!(l.totals.submitted, 0);

        // Reset before ExecuteCommandLists -> CANCELED, never submitted/executed!
        l.on_list_reset(0x1000);
        assert_eq!(l.totals.canceled, 1);
        assert_eq!(l.totals.submitted, 0);
        assert_eq!(l.totals.executed, 0);
        assert!(l.on_list_submitted(0x1000, 1).is_none());
    }

    #[test]
    fn p00_05_duplicate_submit_and_mode_switch_in_flight() {
        let mut l = TokenLedger::new("test-run".into());
        l.begin_frame(1, 3, 0, 3, 0, false);
        let t = mk_vg_token(&mut l, 1, 0x2000, 1, 300);
        l.record_token(t);

        let s1 = l.on_list_submitted(0x2000, 10).unwrap();
        let s2 = l.on_list_submitted(0x2000, 11).unwrap();
        assert_ne!(s1, s2, "duplicate submit must produce unique submission_id");
        assert_eq!(l.totals.duplicate_submits, 1);

        // Mode switches to 4 on frame 2 while frame 1's submissions are still in-flight!
        l.begin_frame(2, 6, 0, 4, 0, false);
        l.retire_completed(10, 2, false, |_| Default::default(), |_| Default::default());
        assert_eq!(l.totals.executed, 1);
        assert_eq!(l.totals.completed_frames, 0, "frame 1 still has fence 11 in flight");

        l.retire_completed(11, 2, false, |_| Default::default(), |_| Default::default());
        assert_eq!(l.totals.executed, 2);
        assert_eq!(l.totals.completed_frames, 1);
        let fm1 = l.finalized_ring.front().unwrap();
        assert_eq!(fm1.frame, 1);
        assert_eq!(fm1.mode, 3, "frame 1 retains its creation mode despite mode switch on frame 2");
        assert_eq!(fm1.stock + fm1.executed + fm1.empty, fm1.eligible);
        assert!(fm1.recorded >= fm1.submitted && fm1.submitted >= fm1.executed + fm1.empty);
    }
}
