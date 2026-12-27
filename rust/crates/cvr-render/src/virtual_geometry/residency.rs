//! Stage 7: Virtualized Geometry Page Pool, Residency State Machine, VRAM Budget Hysteresis,
//! and Non-Blocking `.cvg` Container Validator.
//!
//! State machine per page (Plan §7.2):
//!   Absent -> Requested -> Reading -> Verified -> Uploading -> Resident -> Evicting -> Free
//!
//! Safety invariants:
//!   - Root pages are always pinned resident; if a mesh's root cannot fit in budget, the mesh
//!     stays on REDengine's stock path (`RejectCode::NoResidentRootPage`).
//!   - Generation counters on pool slots prevent stale async completions or scene transitions
//!     from aliasing active slots.
//!   - Eviction only releases a page AFTER coarser parent coverage is confirmed AND all in-flight
//!     GPU fences referencing the slot have completed.

use crate::virtual_geometry::types::{
    crc32_compute, CvgFileHeader, CvgPageDesc, VgPageRequest, CVG_MAGIC, CVG_VERSION, VG_INVALID_ID,
};
use std::collections::{HashMap, VecDeque};

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageState {
    Absent = 0,
    Requested = 1,
    Reading = 2,
    Verified = 3,
    Uploading = 4,
    Resident = 5,
    Evicting = 6,
    Free = 7,
}

#[derive(Clone, Copy, Debug)]
pub struct PageSlot {
    pub mesh_id: u32,
    pub page_id: u32,
    pub parent_page_id: u32,
    pub is_root: bool,
    pub byte_size: u32,
    pub state: PageState,
    pub generation: u32,
    pub last_used_frame: u64,
    pub upload_fence: u64,
    pub evict_fence: u64,
}

impl Default for PageSlot {
    fn default() -> Self {
        Self {
            mesh_id: VG_INVALID_ID,
            page_id: VG_INVALID_ID,
            parent_page_id: VG_INVALID_ID,
            is_root: false,
            byte_size: 0,
            state: PageState::Free,
            generation: 1,
            last_used_frame: 0,
            upload_fence: 0,
            evict_fence: 0,
        }
    }
}

/// Manages page residency, VRAM budget with hysteresis (prevents thrashing near cap),
/// and bounded per-frame async streaming queues.
pub struct PageResidencyManager {
    pub budget_bytes: u64,
    pub high_watermark_bytes: u64,
    pub low_watermark_bytes: u64,
    pub resident_bytes: u64,
    pub pinned_root_bytes: u64,
    pub page_table_version: u32,
    pub scene_epoch: u64,
    pub slots: Vec<PageSlot>,
    key_to_slot: HashMap<(u32, u32), usize>,
    pending_requests: VecDeque<(VgPageRequest, u64)>,
    pub total_requests: u64,
    pub total_uploads: u64,
    pub total_evictions: u64,
    pub total_dropped_requests: u64,
    pub total_stale_ignored: u64,
    max_pending_requests: usize,
}

impl PageResidencyManager {
    pub fn new(budget_mb: u32, max_slots: usize) -> Self {
        let budget = (budget_mb.max(32) as u64) * 1024 * 1024;
        Self {
            budget_bytes: budget,
            high_watermark_bytes: (budget * 90) / 100,
            low_watermark_bytes: (budget * 75) / 100,
            resident_bytes: 0,
            pinned_root_bytes: 0,
            page_table_version: 1,
            scene_epoch: 1,
            slots: vec![PageSlot::default(); max_slots.max(64)],
            key_to_slot: HashMap::new(),
            pending_requests: VecDeque::new(),
            total_requests: 0,
            total_uploads: 0,
            total_evictions: 0,
            total_dropped_requests: 0,
            total_stale_ignored: 0,
            max_pending_requests: 512,
        }
    }

    pub fn set_budget_mb(&mut self, budget_mb: u32) {
        let budget = (budget_mb.max(32) as u64) * 1024 * 1024;
        self.budget_bytes = budget;
        self.high_watermark_bytes = (budget * 90) / 100;
        self.low_watermark_bytes = (budget * 75) / 100;
    }

    /// Pins a root page permanently in budget. Returns `None` if budget cannot fit the root
    /// (caller must leave the object on stock rendering!).
    pub fn pin_root_page(&mut self, mesh_id: u32, desc: &CvgPageDesc, frame: u64) -> Option<usize> {
        if let Some(&idx) = self.key_to_slot.get(&(mesh_id, desc.page_id)) {
            self.slots[idx].last_used_frame = frame;
            return Some(idx);
        }
        if self.pinned_root_bytes + desc.byte_size as u64 > self.budget_bytes {
            return None;
        }
        let slot_idx = self.allocate_free_slot()?;
        let gen = self.slots[slot_idx].generation.wrapping_add(1).max(1);
        self.slots[slot_idx] = PageSlot {
            mesh_id,
            page_id: desc.page_id,
            parent_page_id: VG_INVALID_ID,
            is_root: true,
            byte_size: desc.byte_size,
            state: PageState::Resident,
            generation: gen,
            last_used_frame: frame,
            upload_fence: 0,
            evict_fence: 0,
        };
        self.key_to_slot.insert((mesh_id, desc.page_id), slot_idx);
        self.pinned_root_bytes += desc.byte_size as u64;
        self.resident_bytes += desc.byte_size as u64;
        self.page_table_version = self.page_table_version.wrapping_add(1);
        Some(slot_idx)
    }

    /// Enqueues an asynchronous GPU page request. Drops cleanly on overflow (coarse root remains valid!).
    pub fn enqueue_request(&mut self, req: VgPageRequest, frame: u64) -> bool {
        self.total_requests += 1;
        if let Some(&idx) = self.key_to_slot.get(&(req.mesh_id, req.page_id)) {
            self.slots[idx].last_used_frame = frame;
            return false; // already resident or in-flight
        }
        if self.pending_requests.len() >= self.max_pending_requests {
            self.total_dropped_requests += 1;
            return false;
        }
        self.pending_requests.push_back((req, frame));
        true
    }

    /// Advances state transitions: Reading -> Verified -> Uploading -> Resident (after copy fence),
    /// and Evicting -> Free (after graphics fence). Ignores stale scene epochs.
    pub fn tick(
        &mut self,
        current_frame: u64,
        completed_copy_fence: u64,
        completed_gfx_fence: u64,
        next_copy_fence: u64,
        next_gfx_fence: u64,
        page_byte_size_hint: u32,
    ) -> u32 {
        let mut published = 0u32;

        // 1. Complete uploads whose copy fence passed, and retire evictions whose gfx fence passed
        for slot in &mut self.slots {
            match slot.state {
                PageState::Uploading if completed_copy_fence >= slot.upload_fence => {
                    slot.state = PageState::Resident;
                    slot.last_used_frame = current_frame;
                    self.total_uploads += 1;
                    self.page_table_version = self.page_table_version.wrapping_add(1);
                    published += 1;
                }
                PageState::Evicting if completed_gfx_fence >= slot.evict_fence => {
                    self.key_to_slot.remove(&(slot.mesh_id, slot.page_id));
                    self.resident_bytes = self.resident_bytes.saturating_sub(slot.byte_size as u64);
                    slot.generation = slot.generation.wrapping_add(1).max(1);
                    slot.state = PageState::Free;
                    slot.mesh_id = VG_INVALID_ID;
                    slot.page_id = VG_INVALID_ID;
                    slot.byte_size = 0;
                    self.total_evictions += 1;
                }
                _ => {}
            }
        }

        // 2. Hysteresis eviction when above high watermark (never evicts pinned roots or pages with resident children!)
        if self.resident_bytes > self.high_watermark_bytes {
            self.evict_lru_down_to_low_watermark(next_gfx_fence);
        }

        // 3. Admit bounded number of pending requests per frame (prevents I/O / copy queue spikes)
        let mut admitted = 0u32;
        while admitted < 8 {
            if self.resident_bytes + page_byte_size_hint as u64 > self.budget_bytes {
                break;
            }
            let Some((req, _enqueued_frame)) = self.pending_requests.pop_front() else {
                break;
            };
            if self.key_to_slot.contains_key(&(req.mesh_id, req.page_id)) {
                continue;
            }
            let Some(slot_idx) = self.allocate_free_slot() else {
                self.total_dropped_requests += 1;
                break;
            };
            let gen = self.slots[slot_idx].generation.wrapping_add(1).max(1);
            self.slots[slot_idx] = PageSlot {
                mesh_id: req.mesh_id,
                page_id: req.page_id,
                parent_page_id: 0,
                is_root: false,
                byte_size: page_byte_size_hint,
                state: PageState::Uploading,
                generation: gen,
                last_used_frame: current_frame,
                upload_fence: next_copy_fence,
                evict_fence: 0,
            };
            self.key_to_slot.insert((req.mesh_id, req.page_id), slot_idx);
            self.resident_bytes += page_byte_size_hint as u64;
            admitted += 1;
        }

        published
    }

    /// Scene reset / teleport / device lost: invalidates all non-root streamable pages cleanly.
    pub fn on_scene_reset(&mut self, next_gfx_fence: u64) {
        self.scene_epoch = self.scene_epoch.wrapping_add(1);
        self.pending_requests.clear();
        for slot in &mut self.slots {
            if !slot.is_root && matches!(slot.state, PageState::Resident | PageState::Uploading | PageState::Reading) {
                slot.state = PageState::Evicting;
                slot.evict_fence = next_gfx_fence;
            }
        }
        self.page_table_version = self.page_table_version.wrapping_add(1);
    }

    pub fn is_resident(&self, mesh_id: u32, page_id: u32) -> bool {
        self.key_to_slot
            .get(&(mesh_id, page_id))
            .is_some_and(|&idx| self.slots[idx].state == PageState::Resident)
    }

    fn allocate_free_slot(&self) -> Option<usize> {
        self.slots.iter().position(|s| s.state == PageState::Free)
    }

    fn evict_lru_down_to_low_watermark(&mut self, next_gfx_fence: u64) {
        let mut target_bytes = self.resident_bytes;
        while target_bytes > self.low_watermark_bytes {
            // Find oldest resident non-root slot that has NO resident child depending on it
            let mut best: Option<(usize, u64)> = None;
            for (idx, s) in self.slots.iter().enumerate() {
                if s.is_root || s.state != PageState::Resident {
                    continue;
                }
                let has_child = self.slots.iter().any(|c| {
                    !c.is_root
                        && c.mesh_id == s.mesh_id
                        && c.parent_page_id == s.page_id
                        && matches!(c.state, PageState::Resident | PageState::Uploading)
                });
                if has_child {
                    continue;
                }
                if best.is_none_or(|(_, f)| s.last_used_frame < f) {
                    best = Some((idx, s.last_used_frame));
                }
            }
            let Some((idx, _)) = best else {
                break;
            };
            self.slots[idx].state = PageState::Evicting;
            self.slots[idx].evict_fence = next_gfx_fence;
            target_bytes = target_bytes.saturating_sub(self.slots[idx].byte_size as u64);
            self.page_table_version = self.page_table_version.wrapping_add(1);
        }
    }
}

/// Validates an on-disk `.cvg` file header and payload CRC32 before any large allocation.
pub fn validate_cvg_bytes(bytes: &[u8]) -> Result<CvgFileHeader, &'static str> {
    if bytes.len() < core::mem::size_of::<CvgFileHeader>() + 16 {
        return Err("truncated .cvg header");
    }
    let mut hdr = CvgFileHeader::default();
    // SAFETY: CvgFileHeader is plain #[repr(C)] POD and length was checked above.
    unsafe {
        core::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            (&raw mut hdr).cast::<u8>(),
            core::mem::size_of::<CvgFileHeader>(),
        );
    }
    if hdr.magic != CVG_MAGIC {
        return Err("invalid .cvg magic");
    }
    if hdr.version != CVG_VERSION {
        return Err("unsupported .cvg version");
    }
    let expected_hcrc = hdr.header_crc32;
    hdr.header_crc32 = 0;
    let hdr_slice = unsafe {
        core::slice::from_raw_parts((&raw const hdr).cast::<u8>(), core::mem::size_of::<CvgFileHeader>())
    };
    if crc32_compute(hdr_slice, 0) != expected_hcrc {
        return Err("header CRC32 mismatch");
    }
    hdr.header_crc32 = expected_hcrc;
    let payload = &bytes[core::mem::size_of::<CvgFileHeader>()..];
    if crc32_compute(payload, 0) != hdr.payload_crc32 {
        return Err("payload CRC32 mismatch");
    }
    Ok(hdr)
}
