//! FOVEATED VARIABLE-RATE SHADING UNDER ENGINE STEREO: the engine's own adaptive shading-rate image (FidelityFX VRS,
//! computed every frame by the ComputeShadingRateImage node over the side-by-side target of both eyes, one 16-pixel tile
//! per texel) made coarser in place outside each eye's full-rate centre -- 2x2, and 4x4 beyond a ring with mode 2 --
//! and on the tiles the hidden-area mask hides, each axis the coarser of the engine's rate and the foveation's. The
//! engine binds that image itself for the draws it shades at a variable rate (the G-buffer's scene draws, with the
//! OVERRIDE combiner: ~285 000 draws a second, a census of 2026-11-28) and keeps its adaptive coarse tiles in the
//! centre; the old fixed VRS (fixed_vrs.rs, one eye per target) replaced that image with a fixed one instead.
//!
//! The pass goes at the END of the command list that writes the image (just before its Close): nothing the engine
//! records follows it there, so the engine's cached pipeline, root signature and descriptor heaps need no restoring.
//! That list is found by the image's own barriers, not by a node: the one that moves it into UNORDERED_ACCESS
//! (PrepareShadingRateImage, 0x557C28 in 2.5 -- ComputeShadingRateImage, 0x55831C, only reads it, in
//! NON_PIXEL_SHADER_RESOURCE; Synchronize, 0x655FAC, hands it to the draws as SHADING_RATE_SOURCE: a barrier log of
//! 2026-11-28). Its state at the list's end is followed through the list's later barriers; an enhanced or split barrier
//! on it leaves the frame as the engine made it. The constants are each eye's geometry: its lens axis (foveated::eye_axis), the VRS centre's size and offset
//! (fixed_vrs's applied settings), the hidden area's visible ellipse and FOV in the eye's pixels.
//!
//! Live switch `CyberpunkVR_RateFoveation` (1); `CyberpunkVR_RateFoveationCounts`: passes recorded, frames left as the
//! engine made them (blocked), failures, images seen.


/// The shader's constants (b0, 48 root constants).
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Constants {
    pub grid: [u32; 4],
    pub mode: [u32; 4],
    pub centre: [[f32; 4]; 2],
    pub ring: [[f32; 4]; 2],
    pub axis: [[f32; 4]; 2],
    pub radii: [[f32; 4]; 2],
    pub fov: [[f32; 4]; 2],
}
const _: () = assert!(core::mem::size_of::<Constants>() == 48 * 4);

/// One eye's hidden area in its own pixels: the lens axis, the visible ellipse's radii (left, right, up, down) and the
/// FOV's rectangle (left, top, right, bottom).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EyeHidden {
    pub axis: [f32; 2],
    pub radii: [f32; 4],
    pub fov: [f32; 4],
}

/// The hidden area of an eye `w` x `h` pixels rendering the window `rendered` (tangents), its runtime FOV `fov` and the
/// visible radius in percent of each half-FOV (hidden_area::hidden in pixels).
pub fn eye_hidden(fov: &crate::hidden_area::Fov, rendered: &crate::hidden_area::Fov, radius_percent: f32, w: f32, h: f32) -> Option<EyeHidden> {
    let r = radius_percent * 0.01;
    eye_hidden_radii(fov, rendered, [r * -fov.left, r * fov.right, r * fov.up, r * -fov.down], w, h)
}
/// The same with the visible ellipse's radii in tangents (left, right, up, down) -- for the runtime's outline, the
/// smallest such ellipse holding it (hidden_area::outline_radii): everything outside is hidden for certain.
pub fn eye_hidden_radii(fov: &crate::hidden_area::Fov, rendered: &crate::hidden_area::Fov, radii: [f32; 4], w: f32, h: f32) -> Option<EyeHidden> {
    let (sx, sy) = (rendered.right - rendered.left, rendered.up - rendered.down);
    if !(sx > 0.0 && sy > 0.0 && w > 0.0 && h > 0.0) {
        return None;
    }
    let (px, py) = (w / sx, h / sy);
    let axis = [-rendered.left * px, rendered.up * py];
    Some(EyeHidden {
        axis,
        radii: [radii[0] * px, radii[1] * px, radii[2] * py, radii[3] * py],
        fov: [axis[0] + fov.left * px, axis[1] - fov.up * py, axis[0] + fov.right * px, axis[1] - fov.down * py],
    })
}

/// Places a VRS centre of `width_percent` x `height_percent` of the eye image `w` x `h` centered at `center_uv`,
/// kept inside `[0, w] x [0, h]`, with the 8 % transition ring further out.
pub fn placed_centre(
    width_percent: f32,
    height_percent: f32,
    center_uv: [f32; 2],
    w: f32,
    h: f32,
) -> ([f32; 4], [f32; 4]) {
    let wp = if width_percent.is_finite() { width_percent.clamp(20.0, 100.0) } else { 70.0 };
    let hp = if height_percent.is_finite() { height_percent.clamp(20.0, 100.0) } else { 65.0 };
    let ux = if center_uv[0].is_finite() { center_uv[0] } else { 0.5 };
    let uy = if center_uv[1].is_finite() { center_uv[1] } else { 0.5 };
    let (cw, ch) = (w * wp / 100.0, h * hp / 100.0);
    let (cx, cy) = (ux * w, uy * h);
    let left = (cx - cw * 0.5).clamp(0.0, (w - cw).max(0.0));
    let top = (cy - ch * 0.5).clamp(0.0, (h - ch).max(0.0));
    let centre = [left, top, left + cw, top + ch];
    let (gx, gy) = (0.08 * w, 0.08 * h);
    (centre, [centre[0] - gx, centre[1] - gy, centre[2] + gx, centre[3] + gy])
}

/// The VRS centre of an eye `w` x `h` pixels: `width` x `height` percent of it about the lens axis `axis` (fractions)
/// moved by the offsets (percent), kept inside the image; the ring 8 % of the image further out.
pub fn eye_centre(s: &crate::vrs::Settings, axis: [f32; 2], w: f32, h: f32) -> ([f32; 4], [f32; 4]) {
    placed_centre(s.width, s.height, [axis[0] + s.offset_x / 100.0, axis[1] + s.offset_y / 100.0], w, h)
}

/// The constants for an engine rate image of `tiles` (across, down) of `tile` pixels over two eyes `eye` (w, h) wide side
/// by side; None when there is nothing to coarsen or the image does not hold the eyes.
pub fn constants(
    tiles: (u32, u32),
    tile: u32,
    eye: (u32, u32),
    vrs: &crate::vrs::Settings,
    additional: bool,
    axes: [[f32; 2]; 2],
    hidden: [Option<EyeHidden>; 2],
) -> Option<Constants> {
    constants_with_gaze(tiles, tile, eye, vrs, additional, axes, [None, None], hidden)
}

/// The same as [`constants`], with optional per-eye resolved gaze centres (`eff_uv` from `eye_gaze::resolve_eye_center`,
/// which already includes blended user offsets and clamping).
pub fn constants_with_gaze(
    tiles: (u32, u32),
    tile: u32,
    eye: (u32, u32),
    vrs: &crate::vrs::Settings,
    additional: bool,
    axes: [[f32; 2]; 2],
    gaze: [Option<[f32; 2]>; 2],
    hidden: [Option<EyeHidden>; 2],
) -> Option<Constants> {
    let (ew, eh) = eye;
    if ew == 0 || eh == 0 || tile == 0 || 2 * ew > tiles.0 * tile || eh > tiles.1 * tile {
        return None;
    }
    let mut mode = vrs.mode.clamp(0, 2) as u32;
    if mode == 2 && !additional {
        mode = 1;
    }
    let hidden_on = hidden.iter().any(Option::is_some);
    if mode == 0 && !hidden_on {
        return None;
    }
    let mut k = Constants {
        grid: [tiles.0, tiles.1, tile, ew],
        mode: [mode, if additional { 2 } else { 1 }, hidden_on as u32, 0],
        ..Constants::default()
    };
    let (w, h) = (ew as f32, eh as f32);
    for e in 0..2 {
        let (centre, ring) = match gaze[e] {
            Some(eff_uv) => placed_centre(vrs.width, vrs.height, eff_uv, w, h),
            None => eye_centre(vrs, axes[e], w, h),
        };
        k.centre[e] = centre;
        k.ring[e] = ring;
        // an eye without a hidden area: its whole image visible
        let eh_ = hidden[e].unwrap_or(EyeHidden { axis: [w * 0.5, h * 0.5], radii: [1e9; 4], fov: [-1e9, -1e9, 1e9, 1e9] });
        k.axis[e] = [eh_.axis[0], eh_.axis[1], 0.0, 0.0];
        k.radii[e] = eh_.radii;
        k.fov[e] = eh_.fov;
    }
    Some(k)
}

/// The engine's rate state per tile as the shader combines it: each axis' log2 the coarser of the two.
pub fn combine(engine: u8, level: u32) -> u8 {
    let (x, y) = ((engine >> 2) as u32, (engine & 3) as u32);
    ((x.max(level) << 2) | y.max(level)) as u8
}

/// The shader's level for tile (`tx`, `ty`) of the image (Foveate, line for line): None for a tile it leaves alone (off
/// the grid, over the eyes' seam, or level 0), else the log2 rate both axes are raised to.
pub fn tile_level(k: &Constants, tx: u32, ty: u32) -> Option<u32> {
    if tx >= k.grid[0] || ty >= k.grid[1] {
        return None;
    }
    let tile = k.grid[2] as f32;
    let (mut a, mut b) = ([tx as f32 * tile, ty as f32 * tile], [(tx + 1) as f32 * tile, (ty + 1) as f32 * tile]);
    let mut eye = 0;
    if k.grid[3] > 0 {
        let seam = k.grid[3] as f32;
        if a[0] < seam && b[0] > seam {
            return None;
        }
        if a[0] >= seam {
            eye = 1;
            a[0] -= seam;
            b[0] -= seam;
        }
    }
    let outside = |r: [f32; 4]| b[0] <= r[0] || a[0] >= r[2] || b[1] <= r[1] || a[1] >= r[3];
    let mut level = 0;
    if k.mode[0] > 0 && outside(k.centre[eye]) {
        level = if k.mode[0] == 2 && outside(k.ring[eye]) { 2 } else { 1 };
    }
    if k.mode[2] != 0 {
        let mut hidden = outside(k.fov[eye]);
        if !hidden {
            let (ax, ay) = (k.axis[eye][0], k.axis[eye][1]);
            let q = [ax.max(a[0]).min(b[0]) - ax, ay.max(a[1]).min(b[1]) - ay];
            let r = k.radii[eye];
            let rr = [if q[0] < 0.0 { r[0] } else { r[1] }, if q[1] < 0.0 { r[2] } else { r[3] }];
            let n = [q[0] / rr[0].max(1e-3), q[1] / rr[1].max(1e-3)];
            hidden = n[0] * n[0] + n[1] * n[1] > 1.0;
        }
        if hidden {
            level = 2;
        }
    }
    let level = level.min(k.mode[1]);
    (level > 0).then_some(level)
}

#[cfg(any(feature = "rust-build", test))]
mod descriptors {
    use std::sync::Arc;

    pub(super) const SLOTS: usize = 16;

    pub(super) struct Slot<R> {
        pub(super) image: R,
        // A recording and its queue submissions share this lease with the cache.
        pub(super) lease: Arc<()>,
    }

    pub(super) fn select<R>(slots: &[Option<Slot<R>>; SLOTS], next: usize, matches: impl Fn(&R) -> bool) -> Option<usize> {
        slots.iter().position(|slot| slot.as_ref().is_some_and(|slot| matches(&slot.image)))
            .or_else(|| {
                (0..SLOTS).map(|offset| (next + offset) % SLOTS).find(|&index| {
                    slots[index].as_ref().is_none_or(|slot| Arc::strong_count(&slot.lease) == 1)
                })
            })
    }

    #[cfg(test)]
    #[test]
    fn a_new_image_cannot_replace_a_live_descriptor() {
        let slots = core::array::from_fn(|image| Some(Slot { image, lease: Arc::new(()) }));
        let mut recordings = slots.each_ref().map(|slot| slot.as_ref().unwrap().lease.clone());
        let inflight = recordings[4].clone();
        assert_eq!(select(&slots, 4, |image| *image == 4), Some(4));
        let new_image = |image: &usize| *image == SLOTS;
        assert_eq!(select(&slots, 4, new_image), None);
        recordings[4] = Arc::new(());
        assert_eq!(select(&slots, 4, new_image), None);
        drop(inflight);
        assert_eq!(select(&slots, 4, new_image), Some(4));
    }
}

// ---- the frame (the plugin's hooks call these)

#[cfg(not(feature = "rust-build"))]
pub fn ui_status() -> (u32, u32, bool) {
    (0, 0, false)
}

#[cfg(feature = "rust-build")]
pub use frame::*;
#[cfg(feature = "rust-build")]
mod frame {
    use super::*;
    use super::descriptors::{self, Slot, SLOTS};
    use core::ffi::c_void;
    unsafe extern "C" {
        fn GetMenuMode() -> i32;
    }
    use std::sync::atomic::{
        AtomicBool, AtomicU32, AtomicU64, AtomicUsize,
        Ordering::{Acquire, Relaxed, Release},
    };
    use std::sync::{Arc, Mutex};

    use cvr_host::fast::FastMap;
    use windows::core::{Interface, PCSTR};
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;


    /// Live switch: 0 leaves the engine's rate image as it is.
    #[unsafe(no_mangle)]
    pub static CyberpunkVR_RateFoveation: AtomicU32 = AtomicU32::new(1);
    /// Passes recorded, frames left as the engine made them (ambiguous state or no free descriptor), failures, images,
    /// draws recorded after the image's dispatch on the list that wrote it (they read it before the pass at its end).
    #[unsafe(no_mangle)]
    pub static CyberpunkVR_RateFoveationCounts: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
    /// Diagnostic: 1 copies the rate image before and after the next pass into a readback and logs both histograms
    /// ("[rate-foveation] probe") a few frames later; back to 0 then.
    #[unsafe(no_mangle)]
    pub static CyberpunkVR_RateFoveationProbe: AtomicU32 = AtomicU32::new(0);
    struct Probe {
        readback: ID3D12Resource,
        footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        size: u64,
        frames: u32,
        constants: Constants,
    }
    // SAFETY: a free-threaded D3D12 object, used under the mutex.
    unsafe impl Send for Probe {}
    static PROBE: Mutex<Option<Probe>> = Mutex::new(None);
    fn histogram(bytes: &[u8], footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT, offset: usize) -> [u64; 11] {
        let mut h = [0u64; 11];
        let (w, rows, pitch) = (footprint.Footprint.Width as usize, footprint.Footprint.Height as usize, footprint.Footprint.RowPitch as usize);
        for y in 0..rows {
            for x in 0..w {
                let v = bytes[offset + footprint.Offset as usize + y * pitch + x] as usize;
                h[v.min(10)] += 1;
            }
        }
        h
    }
    fn probe_tick() {
        let mut guard = PROBE.lock().unwrap_or_else(|p| p.into_inner());
        let Some(probe) = guard.as_mut() else { return };
        probe.frames += 1;
        if probe.frames < 6 {
            return;
        }
        let mut data = core::ptr::null_mut();
        let range = D3D12_RANGE { Begin: 0, End: (2 * probe.size) as usize };
        // SAFETY: the readback buffer, written by copies a few frames ago.
        if unsafe { probe.readback.Map(0, Some(&range), Some(&mut data)) }.is_ok() && !data.is_null() {
            // SAFETY: the mapped buffer's bytes.
            let bytes = unsafe { core::slice::from_raw_parts(data as *const u8, (2 * probe.size) as usize) };
            let before = histogram(bytes, &probe.footprint, 0);
            let after = histogram(bytes, &probe.footprint, probe.size as usize);
            cvr_host::log!(
                "[rate-foveation] probe {}x{}: rates (1x1,1x2,2x1,2x2,2x4,4x2,4x4) before {:?} after {:?}; constants {:?}\n",
                probe.footprint.Footprint.Width,
                probe.footprint.Footprint.Height,
                [before[0], before[1], before[4], before[5], before[6], before[9], before[10]],
                [after[0], after[1], after[4], after[5], after[6], after[9], after[10]],
                probe.constants
            );
            // SAFETY: as above.
            unsafe { probe.readback.Unmap(0, None) };
        }
        *guard = None;
        CyberpunkVR_RateFoveationProbe.store(0, Relaxed);
    }

    const SHADER: &str = r#"
    RWTexture2D<uint> Rates : register(u0);
    cbuffer Foveation : register(b0) {
        uint4 grid;      // tiles across, down, the tile's pixels, the right eye's first pixel column (0: one image)
        uint4 mode;      // 0 / 1 2x2 outside the centre / 2 also 4x4 outside the ring; the coarsest log2; the hidden test
        float4 centre[2];
        float4 ring[2];
        float4 axis[2];
        float4 radii[2]; // the visible ellipse's left, right, up, down radii
        float4 fov[2];
    }
    bool Outside(float4 r, float2 a, float2 b) { return b.x <= r.x || a.x >= r.z || b.y <= r.y || a.y >= r.w; }
    [numthreads(8, 8, 1)] void Foveate(uint3 id : SV_DispatchThreadID) {
        if (any(id.xy >= grid.xy)) return;
        float2 a = float2(id.xy) * float(grid.z);
        float2 b = a + float(grid.z);
        uint eye = 0;
        if (grid.w > 0) {
            const float seam = float(grid.w);
            if (a.x < seam && b.x > seam) return;   // a tile over the eyes' seam keeps the engine's rate
            if (a.x >= seam) { eye = 1; a.x -= seam; b.x -= seam; }
        }
        uint level = 0;
        if (mode.x > 0 && Outside(centre[eye], a, b)) level = (mode.x == 2 && Outside(ring[eye], a, b)) ? 2 : 1;
        if (mode.z != 0) {
            bool hidden = Outside(fov[eye], a, b);
            if (!hidden) {
                const float2 q = clamp(axis[eye].xy, a, b) - axis[eye].xy;
                const float2 r = float2(q.x < 0 ? radii[eye].x : radii[eye].y, q.y < 0 ? radii[eye].z : radii[eye].w);
                const float2 n = q / max(r, 1e-3);
                hidden = dot(n, n) > 1.0;
            }
            if (hidden) level = 2;
        }
        level = min(level, mode.y);
        if (level == 0) return;
        const uint e = Rates[id.xy];
        Rates[id.xy] = (max(e >> 2, level) << 2) | max(e & 3, level);
    }
    "#;


    /// The pass is wanted this frame (tick): engine stereo, the switch on, VRS or the hidden area on, no menu.
    static WANTED: AtomicBool = AtomicBool::new(false);
    /// Latest image bound by the engine, used only to discover a writer. Accesses that change it hold MARKS.
    static IMAGE: AtomicUsize = AtomicUsize::new(0);
    /// Each recording follows its own image even when a different list binds a new one.
    struct Mark {
        state: D3D12_RESOURCE_STATES,
        blocked: bool,
        image: ID3D12Resource,
    }
    // SAFETY: D3D12 resources are free-threaded; marks are used under the mutex.
    unsafe impl Send for Mark {}
    static MARKS: Mutex<Option<FastMap<usize, Mark>>> = Mutex::new(None);
    static MARKED: AtomicU32 = AtomicU32::new(0);

    struct Pass {
        root: ID3D12RootSignature,
        pso: ID3D12PipelineState,
        heap: ID3D12DescriptorHeap,
        slots: [Option<Slot<ID3D12Resource>>; SLOTS],
        next: usize,
        stride: u32,
        tile: u32,
        additional: bool,
    }
    // SAFETY: free-threaded D3D12 objects, used under the mutex.
    unsafe impl Send for Pass {}
    /// None: not tried yet; Some(None): unsupported or failed for the process.
    static PASS: Mutex<Option<Option<Pass>>> = Mutex::new(None);
    /// UI status for EngineStereo VRS: 0 = preparing, 1 = ready, 2 = unsupported, 3 = failed.
    static PASS_STATE: AtomicU32 = AtomicU32::new(0);
    /// Packed ready info: `tile_size | ((additional as u32) << 16)`.
    static PASS_INFO: AtomicU32 = AtomicU32::new(0);

    /// Current EngineStereo VRS status for UI display: `(state, tile_size, additional_rates)`.
    pub fn ui_status() -> (u32, u32, bool) {
        let state = PASS_STATE.load(Acquire);
        if state == 1 {
            let info = PASS_INFO.load(Acquire);
            (state, info & 0xFFFF, (info >> 16) != 0)
        } else {
            (state, 0, false)
        }
    }

    fn count(i: usize) {
        CyberpunkVR_RateFoveationCounts[i].fetch_add(1, Relaxed);
    }
    fn internal() -> bool {
        cvr_host::probe::internal()
    }

    /// Tick: once a frame; whether the pass is wanted.
    pub fn tick(vrs_mode: i32) {
        let hidden = crate::used_moved_exports_rest::CyberpunkVR_HiddenAreaEnabled.load(Relaxed) != 0;
        // SAFETY: a plain getter of the plugin.
        let menu = unsafe { GetMenuMode() } != 0 && !crate::menu_lobby::cvr_menu_lobby_world_shown();
        let wanted = CyberpunkVR_RateFoveation.load(Relaxed) != 0 && crate::engine_stereo::enabled() && (vrs_mode != 0 || hidden) && !menu;
        if wanted != WANTED.load(Relaxed) {
            let mut guard = MARKS.lock().unwrap_or_else(|p| p.into_inner());
            if wanted != WANTED.load(Relaxed) {
                IMAGE.store(0, Relaxed);
                if let Some(marks) = guard.as_mut() {
                    marks.clear();
                }
                MARKED.store(0, Relaxed);
                WANTED.store(wanted, Relaxed);
            }
        }
        probe_tick();
    }

    /// The engine bound a rate image (RSSetShadingRateImage).
    pub fn note_image(image: *mut c_void) {
        if image.is_null() || !WANTED.load(Relaxed) || IMAGE.load(Relaxed) == image as usize {
            return;
        }
        let _guard = MARKS.lock().unwrap_or_else(|p| p.into_inner());
        if WANTED.load(Relaxed) && IMAGE.swap(image as usize, Relaxed) != image as usize {
            count(3);
        }
    }


    /// The list's barriers after the original: the list that moves the image into UNORDERED_ACCESS writes it and is
    /// marked; the image's state is followed on a marked list.
    ///
    /// # Safety
    /// `barriers` holds `count` barriers.
    pub unsafe fn note_barriers(list: *mut c_void, count: u32, barriers: *const D3D12_RESOURCE_BARRIER) {
        if barriers.is_null() || internal() {
            return;
        }
        if CyberpunkVR_RateFoveationProbe.load(Relaxed) == 3 {
            // SAFETY: the caller's barriers.
            unsafe { log_image_barriers(list, count, barriers) };
        }
        let candidate = IMAGE.load(Relaxed);
        if candidate == 0 && MARKED.load(Relaxed) == 0 {
            return;
        }
        // SAFETY: the caller's barriers.
        let barriers = unsafe { core::slice::from_raw_parts(barriers, count as usize) };
        if MARKED.load(Relaxed) == 0
            && !barriers.iter().any(|b| transition_resource(b) == Some(candidate))
        {
            return;
        }
        let mut guard = MARKS.lock().unwrap_or_else(|p| p.into_inner());
        if !WANTED.load(Relaxed) || unsafe { GetMenuMode() != 0 } {
            return;
        }
        let candidate = IMAGE.load(Relaxed);
        let marks = guard.get_or_insert_with(cvr_host::fast::fast_map);
        for b in barriers {
            let current = marks.get_mut(&(list as usize));
            if b.Type == D3D12_RESOURCE_BARRIER_TYPE_ALIASING {
                if let Some(mark) = current {
                    // SAFETY: this is an aliasing barrier; a null resource is a wildcard.
                    let alias = unsafe { &b.Anonymous.Aliasing };
                    let before: usize = unsafe { core::mem::transmute_copy(&alias.pResourceBefore) };
                    let after: usize = unsafe { core::mem::transmute_copy(&alias.pResourceAfter) };
                    let image = mark.image.as_raw() as usize;
                    mark.blocked |= before == 0 || before == image || after == 0 || after == image;
                }
                continue;
            }
            let Some(resource) = transition_resource(b) else { continue };
            // SAFETY: transition_resource checked the barrier kind.
            let t = unsafe { &b.Anonymous.Transition };
            let split = b.Flags.0 & (D3D12_RESOURCE_BARRIER_FLAG_BEGIN_ONLY.0 | D3D12_RESOURCE_BARRIER_FLAG_END_ONLY.0) != 0;
            match current {
                Some(mark) if mark.image.as_raw() as usize == resource => {
                    mark.blocked |= split || mark.state != t.StateBefore;
                    mark.state = t.StateAfter;
                }
                None if resource != 0 && resource == candidate && !split && t.StateAfter == D3D12_RESOURCE_STATE_UNORDERED_ACCESS => {
                    let ptr = resource as *mut c_void;
                    // SAFETY: this resource is live in the engine's barrier. Hold it until Close or Reset.
                    if let Some(image) = unsafe { ID3D12Resource::from_raw_borrowed(&ptr) } {
                        marks.insert(list as usize, Mark { state: t.StateAfter, blocked: false, image: image.clone() });
                        MARKED.fetch_add(1, Relaxed);
                    }
                }
                _ => {}
            }
        }
    }

    fn transition_resource(barrier: &D3D12_RESOURCE_BARRIER) -> Option<usize> {
        if barrier.Type != D3D12_RESOURCE_BARRIER_TYPE_TRANSITION {
            return None;
        }
        // SAFETY: read the bits of the transition's borrowed resource pointer.
        Some(unsafe { core::mem::transmute_copy(&barrier.Anonymous.Transition.pResource) })
    }

    /// Diagnostic (probe 3): every distinct transition of the image (node, before, after, the list's mark), logged.
    static LOGGED: Mutex<Vec<(u32, i32, i32, bool)>> = Mutex::new(Vec::new());
    unsafe fn log_image_barriers(list: *mut c_void, count: u32, barriers: *const D3D12_RESOURCE_BARRIER) {
        let image = IMAGE.load(Relaxed);
        for i in 0..count as usize {
            // SAFETY: the caller's barriers.
            let b = unsafe { &*barriers.add(i) };
            if b.Type != D3D12_RESOURCE_BARRIER_TYPE_TRANSITION {
                continue;
            }
            // SAFETY: a transition's member and its pointer's bits.
            let t = unsafe { &b.Anonymous.Transition };
            let resource: usize = unsafe { core::mem::transmute_copy(&t.pResource) };
            if resource != image {
                continue;
            }
            let node = crate::list_detours::Context::read().node();
            let marked = MARKS.lock().unwrap_or_else(|p| p.into_inner()).as_ref().is_some_and(|m| m.contains_key(&(list as usize)));
            let key = (node, t.StateBefore.0, t.StateAfter.0, marked);
            let mut logged = LOGGED.lock().unwrap_or_else(|p| p.into_inner());
            if logged.len() < 64 && !logged.contains(&key) {
                logged.push(key);
                cvr_host::log!(
                    "[rate-foveation] image barrier node=0x{:X} 0x{:X} -> 0x{:X} flags {} marked {}
",
                    node,
                    t.StateBefore.0,
                    t.StateAfter.0,
                    b.Flags.0,
                    marked as i32
                );
            }
        }
    }

    /// The list's enhanced barriers: one on the image leaves the frame as the engine made it.
    ///
    /// # Safety
    /// `groups` holds `count` groups.
    pub unsafe fn note_enhanced(list: *mut c_void, count: u32, groups: *const D3D12_BARRIER_GROUP) {
        if MARKED.load(Relaxed) == 0 || groups.is_null() || internal() {
            return;
        }
        let mut guard = MARKS.lock().unwrap_or_else(|p| p.into_inner());
        let Some(mark) = guard.as_mut().and_then(|marks| marks.get_mut(&(list as usize))) else { return };
        let image = mark.image.as_raw() as usize;
        for g in 0..count as usize {
            // SAFETY: the caller's groups.
            let group = unsafe { &*groups.add(g) };
            if group.Type != D3D12_BARRIER_TYPE_TEXTURE {
                continue;
            }
            // SAFETY: a texture group's member.
            let barriers = unsafe { group.Anonymous.pTextureBarriers };
            if barriers.is_null() {
                continue;
            }
            // SAFETY: the group's barriers.
            for b in unsafe { core::slice::from_raw_parts(barriers, group.NumBarriers as usize) } {
                // SAFETY: the pointer's bits.
                let resource: usize = unsafe { core::mem::transmute_copy(&b.pResource) };
                if resource == image {
                    mark.blocked = true;
                    return;
                }
            }
        }
    }

    /// A draw on `list`: one recorded after the image's write on the list that wrote it reads the image unfoveated.
    pub fn note_draw(list: *mut c_void) {
        if MARKED.load(Relaxed) == 0 || internal() {
            return;
        }
        let guard = MARKS.lock().unwrap_or_else(|p| p.into_inner());
        if guard.as_ref().is_some_and(|m| m.contains_key(&(list as usize))) {
            count(4);
        }
    }

    fn take_mark(list: *mut c_void) -> Option<Mark> {
        if MARKED.load(Relaxed) == 0 || internal() {
            return None;
        }
        let mut guard = MARKS.lock().unwrap_or_else(|p| p.into_inner());
        let mark = guard.as_mut()?.remove(&(list as usize))?;
        MARKED.fetch_sub(1, Relaxed);
        Some(mark)
    }

    /// A reused command list starts a new recording.
    pub fn reset(list: *mut c_void) {
        take_mark(list);
    }

    /// Before the list's Close: the pass at its end when its dispatch wrote the image.
    pub fn before_close(list: *mut c_void) {
        let Some(mark) = take_mark(list) else { return };
        // SAFETY: the menu getter is also checked here because the Present tick may still be one frame behind.
        if mark.blocked || !WANTED.load(Relaxed) || unsafe { GetMenuMode() != 0 } {
            count(1);
            return;
        }
        // SAFETY: the engine's live list, being recorded on this thread.
        let Some(l) = (unsafe { ID3D12GraphicsCommandList::from_raw_borrowed(&list) }) else { return };
        if !record(l, mark.state, &mark.image) {
            count(2);
        }
    }

    fn compile() -> Option<cvr_gpu::dxil::Code> {
        cvr_gpu::dxil::pick(cvr_gpu::dxil::RATE_FOVEATION_CS, || {
            let (mut code, mut error): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
            // SAFETY: the source's bytes and length, NUL-terminated entry and target, out-blobs.
            let hr = unsafe {
                D3DCompile(
                    SHADER.as_ptr() as *const c_void,
                    SHADER.len(),
                    PCSTR::null(),
                    None,
                    None,
                    PCSTR(c"Foveate".as_ptr() as *const u8),
                    PCSTR(c"cs_5_0".as_ptr() as *const u8),
                    1 << 15,
                    0,
                    &mut code,
                    Some(&mut error),
                )
            };
            if hr.is_err() {
                cvr_host::log!("[rate-foveation] the shader did not compile\n");
                return None;
            }
            code
        })
    }

    fn build_resources(device: &ID3D12Device, options: &D3D12_FEATURE_DATA_D3D12_OPTIONS6) -> Option<Pass> {
        let range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
            NumDescriptors: 1,
            ..Default::default()
        };
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 48 },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC { NumParameters: 2, pParameters: params.as_ptr(), ..Default::default() };
        let (mut blob, mut error): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
        // SAFETY (whole block): descriptions on the stack outliving the calls; the live device.
        unsafe {
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut error)).ok()?;
            let blob = blob?;
            let root: ID3D12RootSignature =
                device.CreateRootSignature(0, core::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())).ok()?;
            let code = compile()?;
            let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: core::mem::transmute_copy(&root),
                CS: code.bytecode(),
                ..Default::default()
            };
            let pso: ID3D12PipelineState = device.CreateComputePipelineState(&pso_desc).ok()?;
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: SLOTS as u32,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    ..Default::default()
                })
                .ok()?;
            let _ = heap.SetName(windows::core::w!("CVR_rate_foveation"));
            cvr_host::log!(
                "[rate-foveation] ready: tile {} px, additional rates {}\n",
                options.ShadingRateImageTileSize,
                options.AdditionalShadingRatesSupported.as_bool() as i32
            );
            Some(Pass {
                root,
                pso,
                heap,
                slots: Default::default(),
                next: 0,
                stride: device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV),
                tile: options.ShadingRateImageTileSize,
                additional: options.AdditionalShadingRatesSupported.as_bool(),
            })
        }
    }

    fn build(device: &ID3D12Device) -> Option<Pass> {
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS6::default();
        // SAFETY: the options struct and its size.
        if unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS6,
                &mut options as *mut _ as *mut c_void,
                core::mem::size_of_val(&options) as u32,
            )
        }
        .is_err()
        {
            PASS_STATE.store(3, Release);
            return None;
        }
        if options.VariableShadingRateTier.0 < D3D12_VARIABLE_SHADING_RATE_TIER_2.0 || options.ShadingRateImageTileSize == 0 {
            cvr_host::log!("[rate-foveation] no Tier 2 variable-rate shading: off\n");
            PASS_STATE.store(2, Release);
            return None;
        }
        let Some(pass) = build_resources(device, &options) else {
            PASS_STATE.store(3, Release);
            return None;
        };
        let info = (pass.tile & 0xFFFF) | ((pass.additional as u32) << 16);
        PASS_INFO.store(info, Release);
        PASS_STATE.store(1, Release);
        Some(pass)
    }

    fn transition(resource: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: core::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: the same pointer without an AddRef; ManuallyDrop never releases it.
                    pResource: unsafe { core::mem::transmute_copy(resource) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        }
    }
    fn uav_barrier(resource: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                // SAFETY: the same pointer without an AddRef; ManuallyDrop never releases it.
                UAV: core::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: unsafe { core::mem::transmute_copy(resource) } }),
            },
        }
    }

    /// Each eye's geometry now: its lens axis and hidden area (when the mask is on).
    fn eyes(eye: (u32, u32)) -> ([[f32; 2]; 2], [Option<EyeHidden>; 2]) {
        let axes = [crate::foveated::eye_axis(0), crate::foveated::eye_axis(1)];
        let mut hidden = [None, None];
        let mode = crate::used_moved_exports_rest::CyberpunkVR_HiddenAreaEnabled.load(Relaxed) as i32;
        if mode != 0 {
            let radius = crate::hidden_area::cvr_hidden_area_normalize(crate::hidden_area::Settings {
                enabled: 1,
                radius: f32::from_bits(crate::typed_moved_exports::CyberpunkVR_HiddenAreaRadius.load(Relaxed)),
            })
            .radius;
            for (e, slot) in hidden.iter_mut().enumerate() {
                if let Some((fov, rendered)) = crate::hidden_area_table::eye_frustum(e) {
                    let lens = (mode == crate::hidden_area::LENS).then(|| cvr_xr::visibility_mask::outline(e)).flatten();
                    *slot = match lens {
                        Some(p) => eye_hidden_radii(&fov, &rendered, crate::hidden_area::outline_radii(&p), eye.0 as f32, eye.1 as f32),
                        None => eye_hidden(&fov, &rendered, radius, eye.0 as f32, eye.1 as f32),
                    };
                }
            }
        }
        (axes, hidden)
    }

    fn record(list: &ID3D12GraphicsCommandList, state: D3D12_RESOURCE_STATES, image: &ID3D12Resource) -> bool {
        let image_raw = image.as_raw();
        let _internal = cvr_host::probe::Internal::new();
        let mut guard = PASS.lock().unwrap_or_else(|p| p.into_inner());
        if guard.is_none() {
            let mut device: Option<ID3D12Device> = None;
            // SAFETY: the live list.
            let built = match unsafe { list.GetDevice(&mut device) }.ok().and(device) {
                Some(d) => build(&d),
                None => {
                    PASS_STATE.store(3, Release);
                    None
                }
            };
            *guard = Some(built);
        }
        let Some(Some(pass)) = guard.as_mut() else { return false };
        // SAFETY: the live image.
        let d = unsafe { image.GetDesc() };
        if d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
            || d.Format != DXGI_FORMAT_R8_UINT
            || !d.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
            || d.DepthOrArraySize != 1
            || d.MipLevels != 1
            || d.SampleDesc.Count != 1
            || d.Width > u32::MAX as u64
        {
            return false;
        }
        let vrs = crate::fixed_vrs::applied_settings();
        let eye = crate::engine_stereo::eye_size();
        let (axes, hidden) = eyes(eye);
        let gaze = if vrs.mode != 0 {
            crate::eye_gaze::resolve_eye_centers(axes, vrs.width, vrs.height, vrs.offset_x, vrs.offset_y)
        } else {
            [None, None]
        };
        let Some(k) = constants_with_gaze((d.Width as u32, d.Height), pass.tile, eye, &vrs, pass.additional, axes, gaze, hidden) else {
            return true;
        };
        // SAFETY (whole block): the live device objects, the engine's image and its list being recorded.
        unsafe {
            let Some(slot) = descriptors::select(&pass.slots, pass.next, |cached| cached.as_raw() == image_raw) else {
                count(1);
                return true;
            };
            let keep = [pass.heap.as_raw(), pass.root.as_raw(), pass.pso.as_raw(), image_raw];
            if let Some(entry) = pass.slots[slot].as_ref().filter(|entry| entry.image.as_raw() == image_raw) {
                if !cvr_gpu::command_resources::keep_with_lease(list, &keep, &entry.lease) {
                    return false;
                }
            } else {
                let mut device: Option<ID3D12Device> = None;
                if list.GetDevice(&mut device).is_err() {
                    return false;
                }
                let Some(device) = device else { return false };
                let cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: pass.heap.GetCPUDescriptorHandleForHeapStart().ptr + slot * pass.stride as usize,
                };
                let view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R8_UINT,
                    ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                let lease = Arc::new(());
                if !cvr_gpu::command_resources::keep_with_lease(list, &keep, &lease) {
                    return false;
                }
                device.CreateUnorderedAccessView(image, None, Some(&view), cpu);
                pass.slots[slot] = Some(Slot { image: image.clone(), lease });
                pass.next = (slot + 1) % SLOTS;
            }
            let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
                ptr: pass.heap.GetGPUDescriptorHandleForHeapStart().ptr + (slot * pass.stride as usize) as u64,
            };
            list.ResourceBarrier(&[if state == D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
                uav_barrier(image)
            } else {
                transition(image, state, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)
            }]);
            // The probe: the image as the engine wrote it, before the pass.
            let probe = if CyberpunkVR_RateFoveationProbe.load(Relaxed) == 1 && PROBE.lock().unwrap_or_else(|p| p.into_inner()).is_none() {
                let mut device: Option<ID3D12Device> = None;
                let _ = list.GetDevice(&mut device);
                device.and_then(|device| {
                    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
                    let mut size = 0u64;
                    device.GetCopyableFootprints(&d, 0, 1, 0, Some(&mut footprint), None, None, Some(&mut size));
                    let size = size.div_ceil(512) * 512;
                    let desc = D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: 2 * size,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    };
                    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
                    let mut readback: Option<ID3D12Resource> = None;
                    device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut readback).ok()?;
                    readback.map(|readback| Probe { readback, footprint, size, frames: 0, constants: k })
                })
            } else {
                None
            };
            let copy = |probe: &Probe, slot: u64| {
                let mut placed = probe.footprint;
                placed.Offset += slot * probe.size;
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::transmute_copy(&probe.readback),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: placed },
                };
                let from = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: core::mem::transmute_copy(image),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                list.ResourceBarrier(&[transition(image, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                list.ResourceBarrier(&[transition(image, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            };
            if let Some(p) = &probe {
                let _ = cvr_gpu::command_resources::keep(list, &[p.readback.as_raw()]);
                copy(p, 0);
            }
            list.SetDescriptorHeaps(&[Some(pass.heap.clone())]);
            list.SetComputeRootSignature(&pass.root);
            list.SetPipelineState(&pass.pso);
            list.SetComputeRoot32BitConstants(0, 48, &k as *const Constants as *const c_void, 0);
            list.SetComputeRootDescriptorTable(1, gpu);
            list.Dispatch(k.grid[0].div_ceil(8), k.grid[1].div_ceil(8), 1);
            if let Some(p) = probe {
                list.ResourceBarrier(&[uav_barrier(image)]);
                copy(&p, 1);
                CyberpunkVR_RateFoveationProbe.store(2, Relaxed);
                *PROBE.lock().unwrap_or_else(|q| q.into_inner()) = Some(p);
            }
            list.ResourceBarrier(&[if state == D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
                uav_barrier(image)
            } else {
                transition(image, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, state)
            }]);
        }
        count(0);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hidden_area::Fov;

    fn quest3_left() -> (Fov, Fov) {
        let fov = Fov { left: (-0.942f32).tan(), right: 0.698f32.tan(), up: 0.778f32.tan(), down: (-0.954f32).tan() };
        (fov, fov)
    }

    #[test]
    fn the_coarser_axis_wins() {
        // engine 1x2 (0,1) with ours 2x2 -> 2x2; engine 2x4 (1,2) with ours 2x2 -> 2x4; 4x4 over anything -> 4x4
        assert_eq!(combine(1, 1), 5);
        assert_eq!(combine(6, 1), 6);
        assert_eq!(combine(0, 2), 10);
        assert_eq!(combine(9, 0), 9);
        // never 1x4 or 4x1
        for e in [0u8, 1, 4, 5, 6, 9, 10] {
            for l in 0..3 {
                assert!([0u8, 1, 4, 5, 6, 9, 10].contains(&combine(e, l)), "{e} {l}");
            }
        }
    }

    #[test]
    fn constants_follow_each_eye() {
        let vrs = crate::vrs::Settings { mode: 1, width: 70.0, height: 65.0, offset_x: 0.0, offset_y: 0.0 };
        let (fov, rendered) = quest3_left();
        let hidden = eye_hidden(&fov, &rendered, 100.0, 1081.0, 1169.0).unwrap();
        // the axis 62 % across, 41 % down; radius 100 % touches the panel's edges
        assert!((hidden.axis[0] / 1081.0 - 0.621).abs() < 0.01 && (hidden.axis[1] / 1169.0 - 0.41).abs() < 0.01);
        assert!((hidden.fov[0]).abs() < 0.5 && (hidden.fov[2] - 1081.0).abs() < 0.5);
        let k = constants((136, 74), 16, (1081, 1169), &vrs, true, [[0.621, 0.41], [0.379, 0.41]], [Some(hidden), None]).unwrap();
        assert_eq!(k.grid, [136, 74, 16, 1081]);
        assert_eq!(k.mode, [1, 2, 1, 0]);
        // each centre about its own lens axis: the left eye's towards its right (nasal) side, the right eye's mirrored
        let mid = |r: [f32; 4]| (r[0] + r[2]) * 0.5;
        assert!((mid(k.centre[0]) - 0.621 * 1081.0).abs() < 1.0 && (mid(k.centre[1]) - 0.379 * 1081.0).abs() < 1.0, "{:?}", k.centre);
        // a centre wider than the room beside the axis is kept inside the image
        let wide = crate::vrs::Settings { width: 95.0, ..vrs };
        let (c, _) = eye_centre(&wide, [0.621, 0.41], 1081.0, 1169.0);
        assert!(c[0] >= 0.0 && (c[2] - 1081.0).abs() < 0.5, "{c:?}");
        // no 4x4 ring without mode 2; nothing at all with VRS and the mask off
        let off = crate::vrs::Settings { mode: 0, ..vrs };
        assert!(constants((136, 74), 16, (1081, 1169), &off, true, [[0.5, 0.5]; 2], [None, None]).is_none());
        // an image too small for the eyes is left alone
        assert!(constants((60, 74), 16, (1081, 1169), &vrs, true, [[0.5, 0.5]; 2], [None, None]).is_none());
    }

    /// RDNA 3 under engine stereo (8-pixel tiles, no additional rates, xr_vrs=0, xr_hidden_area=1): the hidden area's
    /// only effect is 2x2 on tiles wholly hidden in their own eye, mirrored between mirrored eyes, none over the seam.
    fn rdna3_hidden_tiles(frusta: [(Fov, Fov); 2]) -> u32 {
        let (ew, eh, tile) = (1080u32, 1168u32, 8u32);
        let hidden = [0, 1].map(|e| eye_hidden(&frusta[e].0, &frusta[e].1, 100.0, ew as f32, eh as f32));
        let axes = [0, 1].map(|e| hidden[e].map_or([0.5, 0.5], |h| [h.axis[0] / ew as f32, h.axis[1] / eh as f32]));
        let vrs = crate::vrs::Settings { mode: 0, width: 75.0, height: 70.0, offset_x: 0.0, offset_y: 0.0 };
        let tiles = ((2 * ew).div_ceil(tile), eh.div_ceil(tile));
        let k = constants(tiles, tile, (ew, eh), &vrs, false, axes, hidden).unwrap();
        assert_eq!(k.mode, [0, 1, 1, 0], "no foveation, 2x2 at most, the hidden test on");
        let per_eye = ew / tile;
        let mut coarse = 0;
        for ty in 0..tiles.1 {
            for tx in 0..tiles.0 {
                let level = tile_level(&k, tx, ty);
                assert!(level.is_none_or(|l| l == 1), "({tx}, {ty}): {level:?}");
                let eye = (tx >= per_eye) as usize;
                let lx = tx - eye as u32 * per_eye;
                if eye == 0 {
                    assert_eq!(level, tile_level(&k, 2 * per_eye - 1 - tx, ty), "mirrored eyes, mirrored tiles ({tx}, {ty})");
                }
                let Some(_) = level else { continue };
                coarse += 1;
                // every pixel centre of a coarse tile is hidden in its own eye's frustum
                let (f, r) = &frusta[eye];
                for py in ty * tile..(ty + 1) * tile {
                    for px in lx * tile..(lx + 1) * tile {
                        let x = r.left + (px as f32 + 0.5) / ew as f32 * (r.right - r.left);
                        let y = r.up - (py as f32 + 0.5) / eh as f32 * (r.up - r.down);
                        assert!(crate::hidden_area::hidden(f, 100.0, x, y), "eye {eye} pixel ({px}, {py}) coarse but visible");
                    }
                }
            }
        }
        // the hidden area off and no VRS: no pass at all
        assert!(constants(tiles, tile, (ew, eh), &vrs, false, axes, [None, None]).is_none());
        coarse
    }
    fn mirrored(f: Fov) -> Fov {
        Fov { left: -f.right, right: -f.left, ..f }
    }

    #[test]
    fn rdna3_hidden_tiles_stay_hidden() {
        let (left, _) = quest3_left();
        // the projection's window: rendered = the runtime FOV
        assert!(rdna3_hidden_tiles([(left, left), (mirrored(left), mirrored(left))]) > 0, "the corners are hidden at radius 100");
        // the game's symmetric window, wider than the asymmetric runtime FOV: the FOV rectangle's test fires too
        let window = Fov { left: -1.45, right: 1.45, up: 1.25, down: -1.25 };
        let wide = rdna3_hidden_tiles([(left, window), (mirrored(left), window)]);
        assert!(wide > rdna3_hidden_tiles([(left, left), (mirrored(left), mirrored(left))]), "{wide}");
    }

    #[test]
    fn constants_with_gaze_fixed_fallback_matches_constants() {
        let vrs = crate::vrs::Settings { mode: 2, width: 60.0, height: 55.0, offset_x: 15.0, offset_y: -10.0 };
        let axes = [[0.621, 0.41], [0.379, 0.41]];
        let (fov, rendered) = quest3_left();
        let hidden = [eye_hidden(&fov, &rendered, 90.0, 1081.0, 1169.0), None];
        let fixed = constants((136, 74), 16, (1081, 1169), &vrs, true, axes, hidden).unwrap();
        let fallback = constants_with_gaze((136, 74), 16, (1081, 1169), &vrs, true, axes, [None, None], hidden).unwrap();
        assert_eq!(fixed, fallback);
    }

    #[test]
    fn constants_with_gaze_places_per_eye_without_double_offset_and_clamps() {
        let (ew, eh) = (1000u32, 800u32);
        let (w, h) = (ew as f32, eh as f32);
        let vrs = crate::vrs::Settings { mode: 2, width: 40.0, height: 50.0, offset_x: 15.0, offset_y: -10.0 };
        let axes = [[0.62, 0.41], [0.38, 0.41]];
        let left_uv = [0.30, 0.60];
        let right_uv = [0.75, 0.25];
        let k = constants_with_gaze((125, 50), 16, (ew, eh), &vrs, true, axes, [Some(left_uv), Some(right_uv)], [None, None]).unwrap();
        let mid_x = |r: [f32; 4]| (r[0] + r[2]) * 0.5;
        let mid_y = |r: [f32; 4]| (r[1] + r[3]) * 0.5;
        assert!((mid_x(k.centre[0]) - left_uv[0] * w).abs() < 1e-3);
        assert!((mid_y(k.centre[0]) - left_uv[1] * h).abs() < 1e-3);
        assert!((mid_x(k.centre[1]) - right_uv[0] * w).abs() < 1e-3);
        assert!((mid_y(k.centre[1]) - right_uv[1] * h).abs() < 1e-3);
        let clamped = constants_with_gaze(
            (125, 50),
            16,
            (ew, eh),
            &vrs,
            true,
            axes,
            [Some([0.02, 0.03]), Some([0.98, 0.97])],
            [None, None],
        )
        .unwrap();
        assert_eq!(clamped.centre[0], [0.0, 0.0, w * 0.4, h * 0.5]);
        assert_eq!(clamped.centre[1], [w * 0.6, h * 0.5, w, h]);
    }

    #[test]
    fn constants_with_gaze_integrates_partial_blink_decay_from_eye_gaze() {
        let _guard = crate::eye_gaze::test_guard();
        let (ew, eh) = (1000u32, 800u32);
        let (w, h) = (ew as f32, eh as f32);
        let vrs = crate::vrs::Settings { mode: 2, width: 40.0, height: 50.0, offset_x: 10.0, offset_y: -5.0 };
        let axes = [[0.62, 0.41], [0.38, 0.41]];
        crate::eye_gaze::set_test_gaze(true, true, crate::eye_gaze::TrackingState::Inactive, 0.4, [[0.30, 0.70], [0.75, 0.25]]);
        let gaze = crate::eye_gaze::resolve_eye_centers(axes, vrs.width, vrs.height, vrs.offset_x, vrs.offset_y);
        assert!(gaze[0].is_some() && gaze[1].is_some());
        let k = constants_with_gaze((125, 50), 16, (ew, eh), &vrs, true, axes, gaze, [None, None]).unwrap();
        let mid_x = |r: [f32; 4]| (r[0] + r[2]) * 0.5;
        let mid_y = |r: [f32; 4]| (r[1] + r[3]) * 0.5;
        assert!((mid_x(k.centre[0]) - 0.552 * w).abs() < 1e-2);
        assert!((mid_y(k.centre[0]) - 0.496 * h).abs() < 1e-2);
        assert!((mid_x(k.centre[1]) - 0.588 * w).abs() < 1e-2);
        assert!((mid_y(k.centre[1]) - 0.316 * h).abs() < 1e-2);
    }
}
