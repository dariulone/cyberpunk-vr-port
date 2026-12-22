//! Swapchain lifecycle, identity, primary selection, and per-backbuffer command-queue tracking.
//!
//! Pure state machine (usable in `cargo test` without `rust-build` or live DXGI) plus small COM-agnostic
//! helpers that `swapchain.rs` drives from its DXGI factory and swapchain detours.
//!
//! Key invariants (empirically verified against Windows 11 Build 26300 D3D12Core/DXGI):
//! - Each tracked swapchain is keyed by its canonical COM `IUnknown` identity, never by raw interface pointer
//!   or `(width, height, format, buffer_count)` alone.
//! - Every swapchain records its `creation_queue` separately from its per-backbuffer `buffer_queues`.
//!   `ResizeBuffers1` with a non-null queue array updates `buffer_queues` per backbuffer while leaving
//!   `creation_queue` untouched; a subsequent plain `ResizeBuffers` (or `ResizeBuffers1` with null queues)
//!   resets all backbuffers back to `creation_queue`.
//! - `BufferCount == 0` in `ResizeBuffers`/`ResizeBuffers1` preserves the previous buffer count.
//! - Failed `CreateSwapChain*` or failed `ResizeBuffers*` calls never mutate existing bindings or generations.
//! - `DXGI_PRESENT_TEST` (`flags & 0x1`) and non-primary/foreign swapchains pass straight through with zero
//!   side effects.

/// `DXGI_PRESENT_TEST` flag (`dxgi.h`).
pub const DXGI_PRESENT_TEST: u32 = 0x0000_0001;

/// Maximum entries retained if destruction notifications are unavailable on a wrapper swapchain.
const MAX_TRACKED_SWAPCHAINS: usize = 64;

/// Properties gathered about a `CreateSwapChain*` candidate before choosing whether to override its size or
/// promote it to the primary game swapchain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CandidateInfo {
    pub hwnd: usize,
    pub is_our_window: bool,
    pub is_direct_queue: bool,
    pub desc_width: u32,
    pub desc_height: u32,
    pub window_width: u32,
    pub window_height: u32,
    pub is_visible: bool,
    pub is_tool_window: bool,
    pub buffer_count: u32,
}

impl CandidateInfo {
    /// Effective swapchain dimensions: explicit `desc` size when non-zero, else window client size.
    pub fn effective_size(&self) -> (u32, u32) {
        let w = if self.desc_width != 0 {
            self.desc_width
        } else {
            self.window_width
        };
        let h = if self.desc_height != 0 {
            self.desc_height
        } else {
            self.window_height
        };
        (w, h)
    }

    /// True if this candidate can plausibly be the game's primary swapchain rather than our own window,
    /// a non-D3D12/non-DIRECT queue, a floating tool/overlay helper window, or a tiny dummy probe surface.
    ///
    /// Deliberately does NOT require `is_visible == true`: Cyberpunk 2077 may create its real main window
    /// hidden at startup and show it after `CreateSwapChainForHwnd`.
    pub fn is_eligible_primary(&self) -> bool {
        if self.is_our_window || !self.is_direct_queue || self.hwnd == 0 || self.is_tool_window {
            return false;
        }
        let (w, h) = self.effective_size();
        if (w > 0 && w <= 64) || (h > 0 && h <= 64) {
            return false;
        }
        if w == 0 && h == 0 && !self.is_visible {
            return false;
        }
        true
    }
}

/// Snapshot of a tracked swapchain's identity and queue mapping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackedSwapchain<Q> {
    pub id: usize,
    pub generation: u64,
    pub hwnd: usize,
    pub device_id: usize,
    pub creation_queue: Q,
    pub buffer_count: u32,
    pub width: u32,
    pub height: u32,
    pub format: i32,
    pub buffer_queues: Vec<Q>,
    pub is_primary: bool,
    pub present_count: u64,
}

/// Result of registering a newly created swapchain after `CreateSwapChain*` returned `S_OK`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegisterOutcome {
    pub generation: u64,
    pub is_primary: bool,
    pub replaced_previous_primary: bool,
    pub previous_primary_id: Option<usize>,
}

/// Decision for a `Present(swapchain, sync_interval, flags)` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PresentDecision<Q> {
    /// `DXGI_PRESENT_TEST`: forward straight to DXGI with zero side effects.
    PassThroughTest,
    /// Swapchain is not the active primary game swapchain: forward straight to DXGI.
    Foreign,
    /// Primary swapchain, but `index` exceeded tracked `buffer_count`.
    IndexOutOfRange {
        generation: u64,
        buffer_count: u32,
    },
    /// Primary game swapchain ready for GPU operations on `queue`.
    Primary {
        id: usize,
        generation: u64,
        hwnd: usize,
        device_id: usize,
        creation_queue: Q,
        queue: Q,
        buffer_count: u32,
        present_count: u64,
    },
}

/// Registry of live D3D12 swapchains observed through our factory hooks.
#[derive(Debug)]
pub struct SwapchainRegistry<Q> {
    entries: Vec<TrackedSwapchain<Q>>,
    primary_id: Option<usize>,
    next_generation: u64,
}

impl<Q> Default for SwapchainRegistry<Q> {
    fn default() -> Self {
        Self::new()
    }
}

impl<Q> SwapchainRegistry<Q> {
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            primary_id: None,
            next_generation: 1,
        }
    }

    pub fn primary_id(&self) -> Option<usize> {
        self.primary_id
    }

    pub fn primary(&self) -> Option<&TrackedSwapchain<Q>> {
        let id = self.primary_id?;
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn get(&self, id: usize) -> Option<&TrackedSwapchain<Q>> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn is_primary(&self, id: usize) -> bool {
        id != 0 && self.primary_id == Some(id)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// True if a `CreateSwapChain*` candidate should receive our early-init / forced-resolution overrides.
    pub fn should_override_create(&self, info: &CandidateInfo, primary_hwnd_alive: bool) -> bool {
        if !info.is_eligible_primary() {
            return false;
        }
        let Some(primary) = self.primary() else {
            return true;
        };
        primary.hwnd == info.hwnd || !primary_hwnd_alive || primary.present_count == 0
    }

    /// Remove a swapchain when its destruction sentinel fires (or explicit teardown runs).
    pub fn on_destroyed(&mut self, id: usize) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.id != id);
        if self.primary_id == Some(id) {
            self.primary_id = None;
        }
        self.entries.len() != before
    }
}

impl<Q: Clone> SwapchainRegistry<Q> {
    fn alloc_generation(&mut self) -> u64 {
        let gen = self.next_generation.max(1);
        self.next_generation = gen.wrapping_add(1).max(1);
        gen
    }

    /// Commit a swapchain AFTER `CreateSwapChain` or `CreateSwapChainForHwnd` returned `S_OK`.
    #[allow(clippy::too_many_arguments)]
    pub fn register_created(
        &mut self,
        id: usize,
        hwnd: usize,
        device_id: usize,
        creation_queue: Q,
        buffer_count: u32,
        width: u32,
        height: u32,
        format: i32,
        eligible: bool,
        primary_hwnd_alive: bool,
    ) -> RegisterOutcome {
        let generation = self.alloc_generation();
        let count = buffer_count.max(1);
        let buffer_queues = vec![creation_queue.clone(); count as usize];
        let previous_primary_id = self.primary_id;

        let (promote, replaced) = if !eligible || id == 0 {
            (false, false)
        } else if let Some(prev_id) = previous_primary_id {
            if prev_id == id {
                (true, true)
            } else if let Some(old) = self.entries.iter().find(|e| e.id == prev_id) {
                let take_over = old.hwnd == hwnd || !primary_hwnd_alive || old.present_count == 0;
                (take_over, take_over)
            } else {
                (true, true)
            }
        } else {
            (true, false)
        };

        if promote {
            for e in &mut self.entries {
                e.is_primary = false;
            }
            self.primary_id = Some(id);
        }

        if let Some(existing) = self.entries.iter_mut().find(|e| e.id == id) {
            existing.generation = generation;
            existing.hwnd = hwnd;
            existing.device_id = device_id;
            existing.creation_queue = creation_queue;
            existing.buffer_count = count;
            existing.width = width;
            existing.height = height;
            existing.format = format;
            existing.buffer_queues = buffer_queues;
            existing.is_primary = promote;
            existing.present_count = 0;
        } else {
            if self.entries.len() >= MAX_TRACKED_SWAPCHAINS {
                if let Some(pos) = self.entries.iter().position(|e| !e.is_primary) {
                    self.entries.remove(pos);
                }
            }
            self.entries.push(TrackedSwapchain {
                id,
                generation,
                hwnd,
                device_id,
                creation_queue,
                buffer_count: count,
                width,
                height,
                format,
                buffer_queues,
                is_primary: promote,
                present_count: 0,
            });
        }

        RegisterOutcome {
            generation,
            is_primary: promote,
            replaced_previous_primary: replaced,
            previous_primary_id: if replaced { previous_primary_id } else { None },
        }
    }

    /// Commit a successful plain `IDXGISwapChain::ResizeBuffers` call.
    ///
    /// On Windows 11 DXGI/D3D12, a plain `ResizeBuffers` after `ResizeBuffers1` resets every backbuffer's
    /// queue ownership back to `creation_queue`. `requested_count == 0` preserves the prior buffer count.
    pub fn on_resize_buffers(
        &mut self,
        id: usize,
        requested_count: u32,
        actual_count: u32,
        width: u32,
        height: u32,
        format: i32,
    ) -> Option<u64> {
        let gen = self.alloc_generation();
        let entry = self.entries.iter_mut().find(|e| e.id == id)?;
        let count = if actual_count > 0 {
            actual_count
        } else if requested_count > 0 {
            requested_count
        } else {
            entry.buffer_count.max(1)
        };
        entry.generation = gen;
        entry.buffer_count = count;
        if width > 0 {
            entry.width = width;
        }
        if height > 0 {
            entry.height = height;
        }
        if format != 0 {
            entry.format = format;
        }
        entry.buffer_queues = vec![entry.creation_queue.clone(); count as usize];
        Some(gen)
    }

    /// Commit a successful `IDXGISwapChain3::ResizeBuffers1` call.
    ///
    /// When `new_queues` is `Some(qs)` (non-null `ppPresentQueue`), updates each backbuffer slot's owning
    /// queue while preserving `creation_queue` (so a later plain `ResizeBuffers` still resets to
    /// `creation_queue`). When `new_queues` is `None` (null `ppPresentQueue`), resets back to `creation_queue`.
    #[allow(clippy::too_many_arguments)]
    pub fn on_resize_buffers1(
        &mut self,
        id: usize,
        requested_count: u32,
        actual_count: u32,
        width: u32,
        height: u32,
        format: i32,
        new_queues: Option<&[Q]>,
    ) -> Option<u64> {
        let gen = self.alloc_generation();
        let entry = self.entries.iter_mut().find(|e| e.id == id)?;
        let count = if actual_count > 0 {
            actual_count
        } else if requested_count > 0 {
            requested_count
        } else {
            entry.buffer_count.max(1)
        };
        entry.generation = gen;
        entry.buffer_count = count;
        if width > 0 {
            entry.width = width;
        }
        if height > 0 {
            entry.height = height;
        }
        if format != 0 {
            entry.format = format;
        }
        entry.buffer_queues = match new_queues {
            Some(qs) if !qs.is_empty() => (0..count as usize)
                .map(|i| qs.get(i).cloned().unwrap_or_else(|| entry.creation_queue.clone()))
                .collect(),
            _ => vec![entry.creation_queue.clone(); count as usize],
        };
        Some(gen)
    }

    /// Resolve a `Present` call against the registry: filters `DXGI_PRESENT_TEST` and non-primary swapchains,
    /// and returns the exact owning command queue for `index`.
    pub fn resolve_present(&mut self, id: usize, index: u32, flags: u32) -> PresentDecision<Q> {
        if flags & DXGI_PRESENT_TEST != 0 {
            return PresentDecision::PassThroughTest;
        }
        if id == 0 || self.primary_id != Some(id) {
            return PresentDecision::Foreign;
        }
        let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) else {
            return PresentDecision::Foreign;
        };
        let Some(queue) = entry.buffer_queues.get(index as usize).cloned() else {
            return PresentDecision::IndexOutOfRange {
                generation: entry.generation,
                buffer_count: entry.buffer_count,
            };
        };
        entry.present_count = entry.present_count.wrapping_add(1);
        PresentDecision::Primary {
            id: entry.id,
            generation: entry.generation,
            hwnd: entry.hwnd,
            device_id: entry.device_id,
            creation_queue: entry.creation_queue.clone(),
            queue,
            buffer_count: entry.buffer_count,
            present_count: entry.present_count,
        }
    }

    /// Current expected buffer count for `id` (used to read `ppPresentQueue` when `ResizeBuffers1` passes
    /// `BufferCount == 0`).
    pub fn buffer_count_of(&self, id: usize) -> Option<u32> {
        self.entries.iter().find(|e| e.id == id).map(|e| e.buffer_count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game_candidate(hwnd: usize) -> CandidateInfo {
        CandidateInfo {
            hwnd,
            is_our_window: false,
            is_direct_queue: true,
            desc_width: 1920,
            desc_height: 1080,
            window_width: 1920,
            window_height: 1080,
            is_visible: true,
            is_tool_window: false,
            buffer_count: 3,
        }
    }

    #[test]
    fn candidate_filters_our_windows_dummies_and_non_direct_queues_but_allows_hidden_game_window() {
        // Real game window hidden at startup is eligible.
        let mut hidden_game = game_candidate(0x1000);
        hidden_game.is_visible = false;
        assert!(hidden_game.is_eligible_primary());

        // Real game window with 0x0 desc falls back to client rect.
        let mut zero_desc = game_candidate(0x1000);
        zero_desc.desc_width = 0;
        zero_desc.desc_height = 0;
        assert!(zero_desc.is_eligible_primary());

        // Tiny dummy probe (8x8 or 64x64) is rejected.
        let mut dummy = game_candidate(0x2000);
        dummy.desc_width = 32;
        dummy.desc_height = 32;
        assert!(!dummy.is_eligible_primary());

        // Hidden 0x0 message window is rejected.
        let mut msg_win = game_candidate(0x2001);
        msg_win.desc_width = 0;
        msg_win.desc_height = 0;
        msg_win.window_width = 0;
        msg_win.window_height = 0;
        msg_win.is_visible = false;
        assert!(!msg_win.is_eligible_primary());

        // Our own mirror/dummy window is rejected.
        let mut ours = game_candidate(0x3000);
        ours.is_our_window = true;
        assert!(!ours.is_eligible_primary());

        // Non-DIRECT queue is rejected.
        let mut compute_q = game_candidate(0x4000);
        compute_q.is_direct_queue = false;
        assert!(!compute_q.is_eligible_primary());

        // Floating tool/overlay window is rejected.
        let mut tool = game_candidate(0x5000);
        tool.is_tool_window = true;
        assert!(!tool.is_eligible_primary());
    }

    #[test]
    fn dummy_before_primary_and_foreign_after_primary_are_isolated() {
        let mut reg = SwapchainRegistry::<u32>::new();
        // Dummy swapchain created before game swapchain (not eligible) does NOT claim primary.
        let dummy = reg.register_created(0xD001, 0xA001, 0xDE01, 10, 2, 16, 16, 28, false, true);
        assert!(!dummy.is_primary);
        assert_eq!(reg.primary_id(), None);

        // Real game swapchain binds as primary.
        let primary = reg.register_created(0x1111, 0xAAAA, 0xDE01, 100, 3, 2064, 2208, 28, true, true);
        assert!(primary.is_primary);
        assert!(!primary.replaced_previous_primary);
        assert_eq!(reg.primary_id(), Some(0x1111));

        // Present once on primary.
        match reg.resolve_present(0x1111, 0, 0) {
            PresentDecision::Primary { queue, generation, present_count, .. } => {
                assert_eq!(queue, 100);
                assert_eq!(generation, primary.generation);
                assert_eq!(present_count, 1);
            }
            other => panic!("expected Primary, got {other:?}"),
        }

        // Foreign overlay swapchain created AFTER primary presents stays foreign and does NOT steal override or primary.
        let foreign_cand = game_candidate(0xBBBB);
        assert!(!reg.should_override_create(&foreign_cand, true));
        let foreign = reg.register_created(0x2222, 0xBBBB, 0xDE01, 200, 2, 1920, 1080, 28, true, true);
        assert!(!foreign.is_primary);
        assert_eq!(reg.primary_id(), Some(0x1111));
        assert_eq!(reg.resolve_present(0x2222, 0, 0), PresentDecision::Foreign);
        assert_eq!(reg.resolve_present(0xD001, 0, 0), PresentDecision::Foreign);
    }

    #[test]
    fn hidden_pre_present_candidate_is_superseded_by_real_game_swapchain() {
        let mut reg = SwapchainRegistry::<u32>::new();
        // Suppose an earlier 1280x720 hidden splash/probe created a swapchain and NEVER presented.
        let first = reg.register_created(0x1001, 0xAA01, 0xDE01, 10, 2, 1280, 720, 28, true, true);
        assert!(first.is_primary);

        // Real game swapchain arrives on another window while `first.present_count == 0` -> takes over!
        let second = reg.register_created(0x1002, 0xAA02, 0xDE01, 20, 3, 4128, 2208, 28, true, true);
        assert!(second.is_primary);
        assert!(second.replaced_previous_primary);
        assert_eq!(second.previous_primary_id, Some(0x1001));
        assert_eq!(reg.primary_id(), Some(0x1002));
        assert_eq!(reg.resolve_present(0x1001, 0, 0), PresentDecision::Foreign);
    }

    #[test]
    fn recreation_with_identical_size_count_format_advances_identity_and_generation() {
        let mut reg = SwapchainRegistry::<u32>::new();
        let first = reg.register_created(0x1111, 0xAAAA, 0xDE01, 100, 3, 4128, 2208, 28, true, true);
        assert!(matches!(reg.resolve_present(0x1111, 0, 0), PresentDecision::Primary { .. }));

        // Game recreates swapchain on the SAME hwnd with identical dims/count/format.
        let same_hwnd = game_candidate(0xAAAA);
        assert!(reg.should_override_create(&same_hwnd, true));
        let second = reg.register_created(0x2222, 0xAAAA, 0xDE01, 101, 3, 4128, 2208, 28, true, true);
        assert!(second.is_primary);
        assert!(second.replaced_previous_primary);
        assert_ne!(second.generation, first.generation);
        assert_eq!(reg.resolve_present(0x1111, 0, 0), PresentDecision::Foreign);
        match reg.resolve_present(0x2222, 2, 0) {
            PresentDecision::Primary { queue, generation, .. } => {
                assert_eq!(queue, 101);
                assert_eq!(generation, second.generation);
            }
            other => panic!("expected Primary, got {other:?}"),
        }
    }

    #[test]
    fn resize_buffers1_per_buffer_queues_and_plain_resize_reset_to_creation_queue() {
        let mut reg = SwapchainRegistry::<u32>::new();
        let created = reg.register_created(0x1111, 0xAAAA, 0xDE01, 10, 2, 1920, 1080, 28, true, true);
        assert_eq!(created.generation, 1);

        // ResizeBuffers1 with alternating queues [A=10, B=20] and BufferCount=0 (preserves count=2).
        let gen2 = reg
            .on_resize_buffers1(0x1111, 0, 2, 2560, 1440, 28, Some(&[10, 20]))
            .unwrap();
        assert!(gen2 > created.generation);
        assert!(matches!(reg.resolve_present(0x1111, 0, 0), PresentDecision::Primary { queue: 10, .. }));
        assert!(matches!(reg.resolve_present(0x1111, 1, 0), PresentDecision::Primary { queue: 20, .. }));

        // ResizeBuffers1 switching both buffers to [B=20, B=20].
        let gen3 = reg
            .on_resize_buffers1(0x1111, 2, 2, 2560, 1440, 28, Some(&[20, 20]))
            .unwrap();
        assert!(gen3 > gen2);
        assert!(matches!(reg.resolve_present(0x1111, 0, 0), PresentDecision::Primary { queue: 20, .. }));
        assert!(matches!(reg.resolve_present(0x1111, 1, 0), PresentDecision::Primary { queue: 20, .. }));

        // Plain ResizeBuffers resets ALL backbuffers back to creation_queue (A=10)!
        let gen4 = reg.on_resize_buffers(0x1111, 0, 2, 2560, 1440, 28).unwrap();
        assert!(gen4 > gen3);
        assert!(matches!(
            reg.resolve_present(0x1111, 0, 0),
            PresentDecision::Primary { queue: 10, creation_queue: 10, .. }
        ));
        assert!(matches!(
            reg.resolve_present(0x1111, 1, 0),
            PresentDecision::Primary { queue: 10, creation_queue: 10, .. }
        ));
    }

    #[test]
    fn present_test_and_out_of_range_and_destruction() {
        let mut reg = SwapchainRegistry::<u32>::new();
        reg.register_created(0x1111, 0xAAAA, 0xDE01, 10, 2, 1920, 1080, 28, true, true);

        // DXGI_PRESENT_TEST passes through without advancing present_count.
        assert_eq!(reg.resolve_present(0x1111, 0, DXGI_PRESENT_TEST), PresentDecision::PassThroughTest);
        assert_eq!(reg.primary().unwrap().present_count, 0);

        // Out-of-range backbuffer index never falls back to 0.
        assert!(matches!(
            reg.resolve_present(0x1111, 2, 0),
            PresentDecision::IndexOutOfRange { buffer_count: 2, .. }
        ));

        // Destruction sentinel clears primary so a subsequent creation on a new hwnd can bind.
        assert!(reg.on_destroyed(0x1111));
        assert_eq!(reg.primary_id(), None);
        let next = reg.register_created(0x2222, 0xBBBB, 0xDE01, 30, 3, 1920, 1080, 28, true, false);
        assert!(next.is_primary);
    }
}
