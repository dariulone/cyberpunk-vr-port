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
//! (PrepareShadingRateImage, 0x33E8A30 in 2.51 -- ComputeShadingRateImage, 0x33E8DE0, only reads it, in
//! NON_PIXEL_SHADER_RESOURCE; Synchronize, 0x33F2130, hands it to the draws as SHADING_RATE_SOURCE: a barrier log of
//! 2026-11-28). Its state at the list's end is followed through the list's later barriers; an enhanced or split barrier
//! on it leaves the frame as the engine made it. The constants are each eye's geometry: its lens axis (foveated::eye_axis), the VRS centre's size and offset
//! (fixed_vrs's applied settings), the hidden area's visible ellipse and FOV in the eye's pixels.
//!
//! Live switches: `CyberpunkVR_RateFoveation` (1), `CyberpunkVR_RateFoveationLights` (0..2),
//! `CyberpunkVR_RateFoveationSkipCompute` (1), `CyberpunkVR_RateFoveationScreenPasses` (0x17),
//! `CyberpunkVR_RateFoveationViewportGuard` (1); counters:
//! `CyberpunkVR_RateFoveationCounts` (passes, blocked, failures, images, draws-after),
//! `CyberpunkVR_RateFoveationSkippedDispatches`, `CyberpunkVR_RateFoveationLightsDraws`,
//! `CyberpunkVR_RateFoveationScreenDraws` (`[Rain, Shadowmask, HeatHaze]`),
//! `CyberpunkVR_RateFoveationBloomDraws` (`[DrawInstanced, DrawIndexedInstanced]`),
//! `CyberpunkVR_RateFoveationMismatchGuards`.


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
/// Whether MAIN's rate image is computed under engine stereo (frame_graph.rs keeps feature 87 for it): for fixed VRS,
/// the adaptive cutoff, foveated lighting VRS while the hidden area is active, or hidden-area-only VRS when engine
/// shading-rate compute skipping is active (`skip_compute` replaces the 0.265 ms ComputeShadingRateImage with our
/// ~0.01 ms RATE_FOVEATION_CS overwrite: 1x1 everywhere visible, 4x4/2x2 strictly in invisible lens-mask corners).
pub fn rate_image_used(vrs_mode: i32, adaptive_cutoff: f32, hidden: bool, lights_mode: u32, skip_compute: bool) -> bool {
    vrs_mode != 0 || adaptive_cutoff > 0.0 || (hidden && (lights_mode != 0 || skip_compute))
}
/// Whether this pass writes into the image: the image is computed, and there is something to coarsen.
pub fn pass_wanted(vrs_mode: i32, adaptive_cutoff: f32, hidden: bool, lights_mode: u32, skip_compute: bool) -> bool {
    rate_image_used(vrs_mode, adaptive_cutoff, hidden, lights_mode, skip_compute) && (vrs_mode != 0 || hidden)
}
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

/// The shader's written rate byte for tile (`tx`, `ty`) in overwrite mode (`mode[3] != 0`, used when the engine's
/// `ComputeShadingRateImage` / `PrepareShadingRateImage` dispatches are bypassed): `None` only for out-of-grid tiles;
/// seam tiles and foveal tiles write `0` (`1x1`), ring writes `5` (`2x2`), outer/hidden writes `10` (`4x4`).
pub fn overwrite_rate(k: &Constants, tx: u32, ty: u32) -> Option<u8> {
    if tx >= k.grid[0] || ty >= k.grid[1] {
        return None;
    }
    let level = tile_level(k, tx, ty).unwrap_or(0);
    Some(((level << 2) | level) as u8)
}

/// Minimal full-grid `1x1` overwrite constants (`mode[3] = 1`), used as a safety fallback if `PrepareShadingRateImage`
/// was skipped on a command list before `constants_with_gaze` returned `None` at `Close`.
pub fn fallback_overwrite_constants(tiles: (u32, u32), tile: u32) -> Constants {
    Constants {
        grid: [tiles.0, tiles.1, tile, 0],
        mode: [0, 1, 0, 1],
        ..Constants::default()
    }
}

/// Whether the engine's `ComputeShadingRateImage` / `PrepareShadingRateImage` dispatches can be safely skipped and
/// replaced with full-grid overwrites in `RATE_FOVEATION_CS`: requires the live switch on, our foveation pass wanted
/// and compiled (`pass_ready`), a discovered rate image, a matching recorded eye resolution (`eye_matched`, letting
/// startup/menu-exit/resolution-change frames initialize cleanly first), adaptive luminance-variance VRS disabled
/// (`cutoff <= 0`), and the HLSL shader (which implements `mode.w` overwrite) active.
pub fn skip_engine_compute(
    skip_switch: bool,
    wanted: bool,
    pass_ready: bool,
    has_image: bool,
    eye_matched: bool,
    adaptive_cutoff: f32,
    hlsl_active: bool,
) -> bool {
    skip_switch && wanted && pass_ready && has_image && eye_matched && !(adaptive_cutoff > 0.0) && hlsl_active
}

/// Multi-frame lifecycle for skipping `ComputeShadingRateImage` / `PrepareShadingRateImage` without racing
/// REDengine 4's parallel worker recording order (`Prepare` routinely records on CPU before `Compute`) or
/// asynchronous `tick()` calls on the Present thread.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipStage {
    /// Both engine dispatches run natively; `RATE_FOVEATION_CS` merges (`mode.w = 0`) when wanted.
    Off = 0,
    /// Ramp-up (`SKIP_TRANSITION_TICKS` ticks): `Compute` still runs natively while `Prepare` skips and
    /// `RATE_FOVEATION_CS` overwrites (`mode.w = 1`), guaranteeing every in-flight `Prepare` is skipping before
    /// `Compute` is ever allowed to skip.
    Arming = 1,
    /// Steady state: both `Compute` and `Prepare` skip; `RATE_FOVEATION_CS` overwrites (`mode.w = 1`).
    FullSkip = 2,
    /// Ramp-down (`SKIP_TRANSITION_TICKS` ticks): `Compute` runs natively while `Prepare` skips and forces a clean
    /// `1x1` full-grid overwrite (`mode.w = 1`), guaranteeing no in-flight frame whose `Compute` saw `FullSkip`
    /// executes engine `Prepare` against unwritten intermediate VRAM.
    Draining = 3,
}

impl SkipStage {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Arming,
            2 => Self::FullSkip,
            3 => Self::Draining,
            _ => Self::Off,
        }
    }
}

/// Number of `tick()` boundaries spent in `Arming` or `Draining` before completing a stage transition (exceeds
/// REDengine 4's CPU command-recording pipeline depth so no in-flight frame straddles `Off` and `FullSkip`).
pub const SKIP_TRANSITION_TICKS: u8 = 2;

/// Packs `(stage, ticks_in_stage)` into one atomic word.
pub fn pack_skip_state(stage: SkipStage, ticks: u8) -> u32 {
    (stage as u32) | ((ticks as u32) << 8)
}

/// Unpacks `(stage, ticks_in_stage)` from the atomic word.
pub fn unpack_skip_state(word: u32) -> (SkipStage, u8) {
    (SkipStage::from_u32(word & 0xFF), ((word >> 8) & 0xFF) as u8)
}

/// Advances the packed skip state at a `tick()` frame boundary.
pub fn advance_skip_state(word: u32, eligible: bool) -> u32 {
    let (stage, ticks) = unpack_skip_state(word);
    match stage {
        SkipStage::Off => {
            if eligible {
                pack_skip_state(SkipStage::Arming, 0)
            } else {
                pack_skip_state(SkipStage::Off, 0)
            }
        }
        SkipStage::Arming => {
            if !eligible {
                // `Compute` never skipped in `Arming`, so dropping straight to `Off` is always safe.
                pack_skip_state(SkipStage::Off, 0)
            } else if ticks.saturating_add(1) >= SKIP_TRANSITION_TICKS {
                pack_skip_state(SkipStage::FullSkip, 0)
            } else {
                pack_skip_state(SkipStage::Arming, ticks.saturating_add(1))
            }
        }
        SkipStage::FullSkip => {
            if eligible {
                pack_skip_state(SkipStage::FullSkip, 0)
            } else {
                // An in-flight `Compute` may have observed `FullSkip`; drain before letting `Prepare` run natively.
                pack_skip_state(SkipStage::Draining, 0)
            }
        }
        SkipStage::Draining => {
            if ticks.saturating_add(1) >= SKIP_TRANSITION_TICKS {
                pack_skip_state(SkipStage::Off, 0)
            } else {
                pack_skip_state(SkipStage::Draining, ticks.saturating_add(1))
            }
        }
    }
}

/// Immediately disarms the packed skip state from any thread (e.g., new `IMAGE` allocation, blocked barrier,
/// failure, or live switch toggle): `FullSkip` enters `Draining(0)`, an in-progress `Draining(t)` keeps its
/// progress (no new `Compute` can skip while draining, preventing livelock), and `Arming`/`Off` drop to `Off(0)`.
pub fn disarm_skip_state(word: u32) -> u32 {
    match unpack_skip_state(word) {
        (SkipStage::FullSkip, _) => pack_skip_state(SkipStage::Draining, 0),
        (SkipStage::Draining, t) => pack_skip_state(SkipStage::Draining, t),
        (SkipStage::Off | SkipStage::Arming, _) => pack_skip_state(SkipStage::Off, 0),
    }
}

/// Whether `ComputeShadingRateImage` (`0x33E8DE0`) may be skipped in `stage`.
pub fn should_skip_compute(stage: SkipStage) -> bool {
    stage == SkipStage::FullSkip
}

/// `PrepareShadingRateImage` skip decision for the active `SkipStage`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrepareSkipAction {
    /// Run the engine's `PrepareShadingRateImage` dispatch normally.
    RunEngine,
    /// Skip `PrepareShadingRateImage` and overwrite with the active foveation constants (`mode.w = 1`).
    SkipAndFoveate,
    /// Skip `PrepareShadingRateImage` while draining from `FullSkip` and overwrite every tile to `1x1`
    /// (`fallback_overwrite_constants`) so the rate image stays valid without reading unwritten intermediate VRAM.
    SkipAndForce1x1,
}

/// Decides `PrepareShadingRateImage`'s action given the latched `SkipStage` and whether this command list carries an
/// unblocked UAV mark on `IMAGE` (`list_marked_unblocked`).
pub fn decide_prepare_skip(stage: SkipStage, list_marked_unblocked: bool) -> PrepareSkipAction {
    if !list_marked_unblocked {
        return PrepareSkipAction::RunEngine;
    }
    match stage {
        SkipStage::Off => PrepareSkipAction::RunEngine,
        SkipStage::Arming | SkipStage::FullSkip => PrepareSkipAction::SkipAndFoveate,
        SkipStage::Draining => PrepareSkipAction::SkipAndForce1x1,
    }
}

/// ComputeShadingRateImage / PrepareShadingRateImage node RVAs (game 2.51, src/Stereo/NodeNames.inc).
pub const PREPARE_SHADING_RATE_IMAGE_NODE: u32 = 0x33E_8A30;
pub const COMPUTE_SHADING_RATE_IMAGE_NODE: u32 = 0x33E_8DE0;

/// Pre-DLSS fullscreen pixel-shader node RVAs eligible for eye-tracked VRS (game 2.51, src/Stereo/NodeNames.inc).
pub const RENDER_LIGHTS_INTEGRATE_NODE: u32 = 0x357_23C0;
pub const SCREEN_SPACE_RAIN_NODE: u32 = 0x358_E020;
pub const RENDER_SHADOWMASK_NODE: u32 = 0x355_4D80;
pub const SCREEN_SPACE_HEAT_HAZE_NODE: u32 = 0x358_FB30;
/// Post-DLSS fullscreen pixel-shader node RVA eligible for dedicated output-res eye-tracked VRS.
pub const APPLY_BLOOM_AND_TONEMAPPING_NODE: u32 = 0x358_3490;

/// Bitmask flags for `CyberpunkVR_RateFoveationScreenPasses` (active whenever eye-tracked VRS is wanted,
/// independent of `RenderLightsIntegrate` `lights_mode`).
pub const SCREEN_PASS_RAIN: u32 = 1 << 0;
pub const SCREEN_PASS_SHADOWMASK: u32 = 1 << 1;
pub const SCREEN_PASS_HEAT_HAZE: u32 = 1 << 2;
/// Optional modifier: allow `4x4` outer-ring OVERRIDE on `ScreenSpaceRain` (default is `2x2` MIN cap).
pub const SCREEN_PASS_RAIN_4X4: u32 = 1 << 3;
/// Post-DLSS `ApplyBloomAndTonemapping` (`0x3583490`) VRS: `2x2` MIN cap (uses dedicated output-res rate image).
pub const SCREEN_PASS_BLOOM_TONEMAP: u32 = 1 << 4;
/// Optional modifier: allow `4x4` outer-ring OVERRIDE on `ApplyBloomAndTonemapping` when bit 4 is set (default is `2x2` MIN cap).
pub const SCREEN_PASS_BLOOM_TONEMAP_4X4: u32 = 1 << 5;
const SCREEN_PASS_ENABLE_MASK: u32 =
    SCREEN_PASS_RAIN | SCREEN_PASS_SHADOWMASK | SCREEN_PASS_HEAT_HAZE | SCREEN_PASS_BLOOM_TONEMAP;
pub const SCREEN_PASS_DEFAULT_MASK: u32 =
    SCREEN_PASS_RAIN | SCREEN_PASS_SHADOWMASK | SCREEN_PASS_HEAT_HAZE | SCREEN_PASS_BLOOM_TONEMAP;

/// Whether any pre-DLSS or post-DLSS fullscreen VRS pass is enabled (modifier bits alone do not activate).
pub fn screen_vrs_active(lights_mode: u32, screen_mask: u32) -> bool {
    lights_mode != 0 || (screen_mask & SCREEN_PASS_ENABLE_MASK) != 0
}

/// Validates a viewport observed in `ApplyBloomAndTonemapping` (`0x3583490`) as a full-output SBS target.
/// Under DLSS/FSR Performance or Ultra Performance, padded half-res bloom mip 0 (`3072x1664` for `6128x3080`
/// output) exceeds `2 * render_eye` — so when `launcher_eye` is known we anchor against output size instead.
pub fn observe_post_eye_candidate(
    vp_x: u32,
    vp_y: u32,
    vp_w: u32,
    vp_h: u32,
    render_eye: (u32, u32),
    launcher_eye: (u32, u32),
) -> Option<(u32, u32)> {
    if vp_x != 0
        || vp_y != 0
        || vp_w % 2 != 0
        || vp_w > 16384
        || vp_h > 8192
        || render_eye.0 == 0
        || render_eye.1 == 0
    {
        return None;
    }
    let min_ok = if launcher_eye.0 > 0 && launcher_eye.1 > 0 {
        vp_w >= launcher_eye.0.saturating_mul(2).saturating_sub(16)
            && vp_h >= launcher_eye.1.saturating_sub(16)
    } else {
        vp_w >= render_eye.0.saturating_mul(2) && vp_h >= render_eye.1
    };
    min_ok.then_some((vp_w / 2, vp_h))
}

/// Decides `(rate, combiners)` for a full-output `ApplyBloomAndTonemapping` (`0x3583490`) draw.
/// Uses the dedicated post-DLSS output-resolution eye size `out_eye`.
pub fn bloom_vrs_params(
    screen_mask: u32,
    vp_x: u32,
    vp_y: u32,
    vp_w: u32,
    vp_h: u32,
    out_eye: (u32, u32),
) -> Option<(i32, [i32; 2])> {
    if screen_mask & SCREEN_PASS_BLOOM_TONEMAP == 0 {
        return None;
    }
    let effective_mode = if screen_mask & SCREEN_PASS_BLOOM_TONEMAP_4X4 != 0 { 2 } else { 1 };
    lights_vrs_params(effective_mode, vp_x, vp_y, vp_w, vp_h, out_eye)
}

/// Decides the per-draw shading rate and combiners for a fullscreen `RenderLightsIntegrate` draw.
///
/// - `mode == 0`: off.
/// - `mode == 1`: `D3D12_SHADING_RATE_2X2` (`5`) + `[PASSTHROUGH (0), MIN (2)]` — keeps `1x1` inside the
///   eye-tracked fovea while capping peripheral light integration at `2x2`.
/// - `mode >= 2`: `D3D12_SHADING_RATE_1X1` (`0`) + `[PASSTHROUGH (0), OVERRIDE (1)]` — uses the full VRS image
///   (up to `4x4` in the outer periphery).
///
/// Matches full-resolution single-eye (`(0 | eye.0, 0, eye.0, eye.1)`) or side-by-side (`(0, 0, 2*eye.0, eye.1)`)
/// viewports and skips half-resolution auxiliary draws (e.g. `740 px`).
pub fn lights_vrs_params(mode: u32, vp_x: u32, vp_y: u32, vp_w: u32, vp_h: u32, eye: (u32, u32)) -> Option<(i32, [i32; 2])> {
    if mode == 0 || eye.0 == 0 || eye.1 == 0 || vp_y != 0 || vp_h != eye.1 {
        return None;
    }
    let sbs = vp_x == 0 && vp_w == eye.0.saturating_mul(2);
    let one_eye = vp_w == eye.0 && (vp_x == 0 || vp_x == eye.0);
    if !sbs && !one_eye {
        return None;
    }
    match mode {
        1 => Some((5, [0, 2])),
        _ => Some((0, [0, 1])),
    }
}

/// Decides `(slot, rate, combiners)` for any VRS-eligible pre-DLSS fullscreen triangle draw:
/// - `slot == 0`: `RenderLightsIntegrate` (gated on `lights_mode`: `1` = 2x2 MIN, `2` = 4x4 OVERRIDE)
/// - `slot == 1`: `ScreenSpaceRain` (`2x2` MIN, or `4x4` OVERRIDE with `SCREEN_PASS_RAIN_4X4`; independent of `lights_mode`)
/// - `slot == 2`: `RenderShadowmask` (`2x2` MIN to preserve shadow silhouettes; independent of `lights_mode`)
/// - `slot == 3`: `ScreenSpaceHeatHaze` (`2x2` MIN; independent of `lights_mode`)
pub fn screen_vrs_params(
    node: u32,
    lights_mode: u32,
    screen_mask: u32,
    vp_x: u32,
    vp_y: u32,
    vp_w: u32,
    vp_h: u32,
    eye: (u32, u32),
) -> Option<(usize, i32, [i32; 2])> {
    let (slot, effective_mode) = match node {
        RENDER_LIGHTS_INTEGRATE_NODE if lights_mode != 0 => (0, lights_mode),
        SCREEN_SPACE_RAIN_NODE if screen_mask & SCREEN_PASS_RAIN != 0 => {
            (1, if screen_mask & SCREEN_PASS_RAIN_4X4 != 0 { 2 } else { 1 })
        }
        RENDER_SHADOWMASK_NODE if screen_mask & SCREEN_PASS_SHADOWMASK != 0 => (2, 1),
        SCREEN_SPACE_HEAT_HAZE_NODE if screen_mask & SCREEN_PASS_HEAT_HAZE != 0 => (3, 1),
        _ => return None,
    };
    let (rate, combiners) = lights_vrs_params(effective_mode, vp_x, vp_y, vp_w, vp_h, eye)?;
    Some((slot, rate, combiners))
}

/// Pixel tolerance when matching a viewport against the pre-DLSS eye/SBS layout of the foveated
/// shading-rate image (absorbs odd-width division rounding in `engine_stereo::eye_size()`).
const VIEWPORT_MATCH_TOLERANCE_F32: f32 = 2.5;

/// Replaces the screen-space shading-rate image contribution with `1x1` while preserving exact
/// D3D12 Tier 2 combiner semantics (`R_final = combine(c1, R_01, R_img)`):
/// - `PASSTHROUGH (0)`: image unused, unchanged.
/// - `MAX (3)` / `SUM (4)`: `max(R_01, 1x1) = sum(R_01, 1x1) = R_01` -> `(rate, [combiners[0], PASSTHROUGH])`.
/// - `OVERRIDE (1)` / `MIN (2)` / other: `override(R_01, 1x1) = min(R_01, 1x1) = 1x1` -> `(1x1, [PASSTHROUGH, PASSTHROUGH])`.
#[inline]
pub fn sanitized_vrs_state(rate: i32, combiners: [i32; 2]) -> (i32, [i32; 2]) {
    match combiners[1] {
        0 => (rate, combiners),
        3 | 4 => (rate, [combiners[0], 0]),
        _ => (0, [0, 0]),
    }
}

/// Whether a single floating-point viewport `[TopLeftX, TopLeftY, Width, Height]` aligns with the
/// two-eye side-by-side pre-DLSS shading-rate image built for `eye = (ew, eh)`:
/// - Left eye: `(0, 0, ew, eh)`
/// - Right eye: `(ew, 0, ew, eh)`
/// - Side-by-side: `(0, 0, 2 * ew, eh)`
///
/// Negative origins, non-finite coordinates, or out-of-range dimensions return `false` so callers
/// fail closed (guard) rather than leaving mismatched shading-rate coordinates active.
#[inline]
pub fn viewport_matches_foveated_eye_f32(vp: [f32; 4], eye: (u32, u32)) -> bool {
    let (ew, eh) = eye;
    let [x, y, w, h] = vp;
    if ew == 0
        || eh == 0
        || !x.is_finite()
        || !y.is_finite()
        || !w.is_finite()
        || !h.is_finite()
        || x < 0.0
        || y < 0.0
        || w < 1.0
        || h < 1.0
        || w > 16384.0
        || h > 16384.0
    {
        return false;
    }
    let (ewf, ehf) = (ew as f32, eh as f32);
    if y > VIEWPORT_MATCH_TOLERANCE_F32 || (h - ehf).abs() > VIEWPORT_MATCH_TOLERANCE_F32 {
        return false;
    }
    let sbs = x <= VIEWPORT_MATCH_TOLERANCE_F32 && (w - ewf * 2.0).abs() <= VIEWPORT_MATCH_TOLERANCE_F32;
    let one_eye = (w - ewf).abs() <= VIEWPORT_MATCH_TOLERANCE_F32
        && (x <= VIEWPORT_MATCH_TOLERANCE_F32 || (x - ewf).abs() <= VIEWPORT_MATCH_TOLERANCE_F32);
    sbs || one_eye
}

/// Whether a single integer viewport `(vp_x, vp_y, vp_w, vp_h)` aligns with `eye = (ew, eh)`.
pub fn viewport_matches_foveated_eye(vp_x: u32, vp_y: u32, vp_w: u32, vp_h: u32, eye: (u32, u32)) -> bool {
    viewport_matches_foveated_eye_f32([vp_x as f32, vp_y as f32, vp_w as f32, vp_h as f32], eye)
}

/// Returns the first active viewport in `viewports` that does not match `eye` (or optional DRS
/// `fallback_eye`) when `bound_image == foveated_image` and `combiners[1] != PASSTHROUGH`.
///
/// Unused zero-area slots (`Width == 0.0 && Height == 0.0`) in a multi-viewport bind cannot
/// rasterize pixels and are skipped; non-zero degenerate, negative-origin, or non-finite active
/// viewports return `Some(vp)` so the draw is guarded.
///
/// Returns `None` when `bound_image` is not `foveated_image`, the image combiner is `PASSTHROUGH`
/// (`0`), `eye` is unknown, or `viewports` is empty (unknown viewport state).
pub fn first_mismatched_foveated_viewport(
    bound_image: usize,
    foveated_image: usize,
    combiners: [i32; 2],
    viewports: &[[f32; 4]],
    eye: (u32, u32),
    fallback_eye: (u32, u32),
) -> Option<[f32; 4]> {
    if foveated_image == 0
        || bound_image != foveated_image
        || combiners[1] == 0
        || eye.0 == 0
        || eye.1 == 0
        || viewports.is_empty()
    {
        return None;
    }
    let use_fallback = fallback_eye != eye && fallback_eye.0 > 0 && fallback_eye.1 > 0;
    for &vp in viewports {
        if vp[2] == 0.0 && vp[3] == 0.0 {
            continue;
        }
        if !viewport_matches_foveated_eye_f32(vp, eye)
            && !(use_fallback && viewport_matches_foveated_eye_f32(vp, fallback_eye))
        {
            return Some(vp);
        }
    }
    None
}

// ---- the frame (the plugin's hooks call these)

#[cfg(not(feature = "rust-build"))]
static STUB_LIGHTS_MODE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
#[cfg(not(feature = "rust-build"))]
pub fn ui_status() -> (u32, u32, bool) {
    (0, 0, false)
}
#[cfg(not(feature = "rust-build"))]
pub fn set_lights_mode(mode: u32) {
    STUB_LIGHTS_MODE.store(mode.min(2), core::sync::atomic::Ordering::Relaxed);
}
#[cfg(not(feature = "rust-build"))]
pub fn lights_mode() -> u32 {
    STUB_LIGHTS_MODE.load(core::sync::atomic::Ordering::Relaxed)
}
#[cfg(not(feature = "rust-build"))]
pub fn hidden_skip_compute_active() -> bool {
    false
}
#[cfg(not(feature = "rust-build"))]
pub fn shutdown() {}

#[cfg(feature = "rust-build")]
pub use frame::*;
#[cfg(feature = "rust-build")]
mod frame {
    use super::*;
    use core::ffi::c_void;
    unsafe extern "C" {
        fn GetMenuMode() -> i32;
    }
    use std::sync::atomic::{
        AtomicBool, AtomicU32, AtomicU64, AtomicUsize,
        Ordering::{AcqRel, Acquire, Relaxed, Release},
    };
    use std::sync::Mutex;

    use cvr_host::fast::FastMap;
    use windows::core::{Interface, PCSTR};
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;


    /// Live switch: 0 leaves the engine's rate image as it is.
    #[unsafe(no_mangle)]
    pub static CyberpunkVR_RateFoveation: AtomicU32 = AtomicU32::new(1);
    /// Live switch for RenderLightsIntegrate (0x35723C0) eye-tracked VRS: 0 = off, 1 = 2x2 cap (MIN), 2 = full VRS (OVERRIDE).
    #[unsafe(no_mangle)]
    pub static CyberpunkVR_RateFoveationLights: AtomicU32 = AtomicU32::new(0);
    pub fn set_lights_mode(mode: u32) {
        CyberpunkVR_RateFoveationLights.store(mode.min(2), Relaxed);
    }
    pub fn lights_mode() -> u32 {
        CyberpunkVR_RateFoveationLights.load(Relaxed)
    }
    /// Whether `RATE_FOVEATION_CS` can skip the engine's shading-rate compute dispatches so hidden-area-only VRS
    /// (`xr_vrs=0`, `xr_hidden_area!=0`) stays net-positive without paying for `ComputeShadingRateImage`.
    pub fn hidden_skip_compute_active() -> bool {
        CyberpunkVR_RateFoveation.load(Relaxed) != 0
            && CyberpunkVR_RateFoveationSkipCompute.load(Relaxed) != 0
            && cvr_gpu::dxil::hlsl_for(cvr_gpu::dxil::RATE_FOVEATION_CS)
            && PASS_STATE.load(Acquire) <= 1
    }
    /// Live switch: 1 skips the engine's FidelityFX ComputeShadingRateImage / PrepareShadingRateImage dispatches when
    /// `xr_vrs_adaptive_cutoff == 0` and overwrites every tile directly in `RATE_FOVEATION_CS`.
    #[unsafe(no_mangle)]
    pub static CyberpunkVR_RateFoveationSkipCompute: AtomicU32 = AtomicU32::new(1);
    /// Number of skipped engine shading-rate compute dispatches.
    #[unsafe(no_mangle)]
    pub static CyberpunkVR_RateFoveationSkippedDispatches: AtomicU64 = AtomicU64::new(0);
    /// Live bitmask for additional pre- and post-DLSS fullscreen PS passes wrapped with eye-tracked VRS whenever VRS is wanted
    /// (decoupled from `CyberpunkVR_RateFoveationLights` so disabling `RenderLightsIntegrate` VRS keeps these passes):
    /// bit 0 = ScreenSpaceRain, bit 1 = RenderShadowmask, bit 2 = ScreenSpaceHeatHaze,
    /// bit 3 = allow 4x4 outer ring on ScreenSpaceRain,
    /// bit 4 = ApplyBloomAndTonemapping 2x2 MIN, bit 5 = 4x4 OVERRIDE outer ring (default 0x17).
    #[unsafe(no_mangle)]
    pub static CyberpunkVR_RateFoveationScreenPasses: AtomicU32 = AtomicU32::new(SCREEN_PASS_DEFAULT_MASK);
    /// Live switch: 1 disables screen-space VRS image lookup on draws whose viewport does not match
    /// the foveated pre-DLSS shading-rate image (e.g. post-DLSS apartment mirrors).
    #[unsafe(no_mangle)]
    pub static CyberpunkVR_RateFoveationViewportGuard: AtomicU32 = AtomicU32::new(1);
    /// Full-res wrapped draw counts for `[ScreenSpaceRain, RenderShadowmask, ScreenSpaceHeatHaze]`.
    #[unsafe(no_mangle)]
    pub static CyberpunkVR_RateFoveationScreenDraws: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    /// Wrapped full-output `ApplyBloomAndTonemapping` (`0x3583490`) draw counts: `[DrawInstanced, DrawIndexedInstanced]`.
    #[unsafe(no_mangle)]
    pub static CyberpunkVR_RateFoveationBloomDraws: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    /// Full-res RenderLightsIntegrate draws wrapped with eye-tracked VRS.
    #[unsafe(no_mangle)]
    pub static CyberpunkVR_RateFoveationLightsDraws: AtomicU64 = AtomicU64::new(0);
    /// Draws guarded against mismatched foveated shading-rate image coordinates.
    #[unsafe(no_mangle)]
    pub static CyberpunkVR_RateFoveationMismatchGuards: AtomicU64 = AtomicU64::new(0);
    /// Passes recorded, frames left as the engine made them (an enhanced or split barrier on the image), failures, images,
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
        uint4 mode;      // 0 / 1 2x2 outside the centre / 2 also 4x4 outside the ring; coarsest log2; hidden test; overwrite all tiles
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
        bool seam_tile = false;
        if (grid.w > 0) {
            const float seam = float(grid.w);
            if (a.x < seam && b.x > seam) {
                seam_tile = true;
            } else if (a.x >= seam) {
                eye = 1; a.x -= seam; b.x -= seam;
            }
        }
        uint level = 0;
        if (!seam_tile) {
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
        }
        if (mode.w != 0) {
            Rates[id.xy] = (level << 2) | level;
            return;
        }
        if (seam_tile || level == 0) return;
        const uint e = Rates[id.xy];
        Rates[id.xy] = (max(e >> 2, level) << 2) | max(e & 3, level);
    }
    "#;


    /// The pass is wanted this frame (tick): engine stereo, the switch on, VRS or the hidden area on, no menu.
    static WANTED: AtomicBool = AtomicBool::new(false);
    /// The rate image the engine last bound (unowned; the pass holds its own reference).
    static IMAGE: AtomicUsize = AtomicUsize::new(0);
    /// Seqlock + writer mutex for tear-free, shutdown-safe publication of `(FOVEATED_IMAGE, FOVEATED_EYE)`.
    /// Lock order when nested: `PASS` -> `FOVEATED_WRITE` (never reversed; draw hot path is lock-free).
    static FOVEATED_WRITE: Mutex<()> = Mutex::new(());
    static FOVEATED_SEQ: AtomicU32 = AtomicU32::new(0);
    /// Pointer identity of the shading-rate image actually foveated by `record()` (address-compare only, never dereferenced).
    static FOVEATED_IMAGE: AtomicUsize = AtomicUsize::new(0);
    /// Packed `(eye_w << 32) | eye_h` matching the exact eye dimensions written into `FOVEATED_IMAGE`.
    static FOVEATED_EYE: AtomicU64 = AtomicU64::new(0);
    fn pack_eye(eye: (u32, u32)) -> u64 {
        ((eye.0 as u64) << 32) | (eye.1 as u64)
    }
    fn store_foveated_locked(image: usize, eye: (u32, u32)) {
        let seq = FOVEATED_SEQ.load(Relaxed);
        FOVEATED_SEQ.store(seq.wrapping_add(1), Release);
        core::sync::atomic::fence(Release);
        FOVEATED_IMAGE.store(image, Relaxed);
        FOVEATED_EYE.store(pack_eye(eye), Relaxed);
        FOVEATED_SEQ.store(seq.wrapping_add(2), Release);
    }
    fn publish_foveated_image(image: usize, eye: (u32, u32)) {
        let _lock = FOVEATED_WRITE.lock().unwrap_or_else(|p| p.into_inner());
        if WANTED.load(Acquire) && IMAGE.load(Acquire) == image {
            store_foveated_locked(image, eye);
        }
    }
    fn clear_foveated_image() {
        let _lock = FOVEATED_WRITE.lock().unwrap_or_else(|p| p.into_inner());
        store_foveated_locked(0, (0, 0));
    }
    /// Lock-free tear-free read of the foveated eye dimensions when `bound_image` matches `FOVEATED_IMAGE`.
    #[inline]
    fn read_foveated_eye_for(bound_image: usize) -> Option<(u32, u32)> {
        if bound_image == 0 || FOVEATED_IMAGE.load(Acquire) != bound_image {
            return None;
        }
        for _ in 0..2 {
            let s0 = FOVEATED_SEQ.load(Acquire);
            if s0 & 1 != 0 {
                core::hint::spin_loop();
                continue;
            }
            let img = FOVEATED_IMAGE.load(Relaxed);
            let packed = FOVEATED_EYE.load(Relaxed);
            core::sync::atomic::fence(Acquire);
            if FOVEATED_SEQ.load(Relaxed) == s0 {
                if img != bound_image {
                    return None;
                }
                let eye = ((packed >> 32) as u32, packed as u32);
                return (eye.0 > 0 && eye.1 > 0).then_some(eye);
            }
        }
        None
    }
    /// The last shading-rate image actually foveated by `record()`, with its eye dimensions.
    struct FoveatedImage {
        resource: ID3D12Resource,
        eye: (u32, u32),
    }
    // SAFETY: free-threaded COM object, accessed under the mutex.
    unsafe impl Send for FoveatedImage {}
    static LAST_IMAGE: Mutex<Option<FoveatedImage>> = Mutex::new(None);
    /// Dedicated post-DLSS output-resolution shading-rate image for `ApplyBloomAndTonemapping` (`0x3583490`).
    static POST_IMAGE: Mutex<Option<FoveatedImage>> = Mutex::new(None);
    /// Packed `(out_eye_w << 32) | out_eye_h` observed from full-output SBS `0x3583490` draws.
    static OBSERVED_POST_EYE: AtomicU64 = AtomicU64::new(0);
    /// Distinct `(vp_x, vp_y, vp_w, vp_h, count, indexed)` logged once under probe mode 3.
    static BLOOM_LOGGED: Mutex<Vec<(u32, u32, u32, u32, u32, bool)>> = Mutex::new(Vec::new());
    fn post_vrs_wanted() -> bool {
        WANTED.load(Relaxed) && (CyberpunkVR_RateFoveationScreenPasses.load(Relaxed) & SCREEN_PASS_BLOOM_TONEMAP) != 0
    }
    fn resolve_post_eye() -> Option<(u32, u32)> {
        let packed = OBSERVED_POST_EYE.load(Relaxed);
        let eye = if packed != 0 {
            ((packed >> 32) as u32, packed as u32)
        } else {
            let (lw, lh) = crate::engine_stereo::launcher_size();
            if lw > 0 && lh > 0 { (lw as u32, lh as u32) } else { return None }
        };
        (eye.0 >= 1 && eye.0 <= 8192 && eye.1 >= 1 && eye.1 <= 8192).then_some(eye)
    }
    /// Maximum D3D12 viewports per pipeline (`D3D12_VIEWPORT_AND_SCISSORRECT_OBJECT_COUNT_PER_PIPELINE`).
    const MAX_LIST_VIEWPORTS: usize = 16;
    /// Per-list engine-side viewport & VRS state for `RenderLightsIntegrate` VRS and mismatched-viewport guarding.
    #[derive(Clone, Copy, Default)]
    struct ListVrs {
        rate: i32,
        combiners: [i32; 2],
        image: usize,
        vp: [[f32; 4]; MAX_LIST_VIEWPORTS],
        vp_count: u8,
        known: bool,
        active: bool,
    }
    /// Registry of per-list VRS states (leaked like `fixed_vrs::STATES`, mutated only by the recording thread).
    static LIST_VRS: Mutex<Option<FastMap<usize, usize>>> = Mutex::new(None);
    static LIST_VRS_EVER: AtomicBool = AtomicBool::new(false);
    static LIST_VRS_INSERT_GEN: AtomicU32 = AtomicU32::new(0);
    thread_local! {
        static LIST_VRS_CACHED: core::cell::Cell<(usize, usize, u32)> = const { core::cell::Cell::new((0, 0, 0)) };
    }

    fn find_list_vrs(list: *mut c_void, create: bool) -> Option<&'static mut ListVrs> {
        let key = list as usize;
        let gen = LIST_VRS_INSERT_GEN.load(Acquire);
        let (previous, cached, cached_gen) = LIST_VRS_CACHED.get();
        if previous == key && (cached != 0 || (!create && cached_gen == gen)) {
            // SAFETY: leaked state for this command list, touched only by the single thread recording it.
            return (cached != 0).then(|| unsafe { &mut *(cached as *mut ListVrs) });
        }
        let (found, next_gen) = {
            let mut guard = LIST_VRS.lock().unwrap_or_else(|p| p.into_inner());
            let map = guard.get_or_insert_with(cvr_host::fast::fast_map);
            match map.get(&key) {
                Some(&ptr) => (ptr, LIST_VRS_INSERT_GEN.load(Relaxed)),
                None if create => {
                    let ptr = Box::into_raw(Box::<ListVrs>::default()) as usize;
                    map.insert(key, ptr);
                    (ptr, LIST_VRS_INSERT_GEN.fetch_add(1, Release).wrapping_add(1))
                }
                None => (0, LIST_VRS_INSERT_GEN.load(Relaxed)),
            }
        };
        LIST_VRS_CACHED.set((key, found, next_gen));
        // SAFETY: as above.
        (found != 0).then(|| unsafe { &mut *(found as *mut ListVrs) })
    }

    fn lights_tracking() -> bool {
        WANTED.load(Relaxed)
            && screen_vrs_active(
                CyberpunkVR_RateFoveationLights.load(Relaxed),
                CyberpunkVR_RateFoveationScreenPasses.load(Relaxed),
            )
    }
    fn list_vrs_tracking() -> bool {
        WANTED.load(Relaxed)
            && (CyberpunkVR_RateFoveationViewportGuard.load(Relaxed) != 0 || lights_tracking())
    }
    pub fn note_list_reset(list: *mut c_void) {
        if list.is_null() || internal() {
            return;
        }
        if !list_vrs_tracking() {
            if LIST_VRS_EVER.load(Acquire) {
                if let Some(s) = find_list_vrs(list, false) {
                    s.active = false;
                    s.known = false;
                }
            }
            return;
        }
        // SAFETY: live command list being reset or cleared on this thread.
        let direct = unsafe { ID3D12GraphicsCommandList::from_raw_borrowed(&list) }
            .is_some_and(|l| unsafe { l.GetType() } == D3D12_COMMAND_LIST_TYPE_DIRECT);
        if !direct {
            if LIST_VRS_EVER.load(Acquire) {
                if let Some(s) = find_list_vrs(list, false) {
                    s.active = false;
                    s.known = false;
                }
            }
            return;
        }
        if let Some(s) = find_list_vrs(list, true) {
            *s = ListVrs { known: true, active: true, ..ListVrs::default() };
            LIST_VRS_EVER.store(true, Release);
        }
    }
    pub fn note_list_invalidate(list: *mut c_void) {
        if list.is_null() || internal() || !LIST_VRS_EVER.load(Acquire) {
            return;
        }
        if let Some(s) = find_list_vrs(list, false) {
            s.known = false;
        }
    }
    pub fn note_list_close(list: *mut c_void) {
        if list.is_null() || internal() || !LIST_VRS_EVER.load(Acquire) {
            return;
        }
        if let Some(s) = find_list_vrs(list, false) {
            s.active = false;
            s.known = false;
        }
    }
    fn viewport_to_u32(v: [f32; 4]) -> Option<[u32; 4]> {
        let [x, y, w, h] = v;
        if x.is_finite()
            && y.is_finite()
            && w.is_finite()
            && h.is_finite()
            && x >= 0.0
            && y >= 0.0
            && x <= 16384.0
            && y <= 16384.0
            && w >= 1.0
            && h >= 1.0
            && w <= 16384.0
            && h <= 16384.0
        {
            Some([(x + 0.5) as u32, (y + 0.5) as u32, (w + 0.5) as u32, (h + 0.5) as u32])
        } else {
            None
        }
    }
    /// # Safety
    /// `viewports` holds `count` viewports or is null.
    pub unsafe fn note_viewport(list: *mut c_void, count: u32, viewports: *const D3D12_VIEWPORT) {
        if list.is_null() || internal() || !LIST_VRS_EVER.load(Acquire) {
            return;
        }
        let Some(s) = find_list_vrs(list, false).filter(|s| s.active) else { return };
        s.vp_count = 0;
        if count == 0 || viewports.is_null() {
            return;
        }
        let n = (count as usize).min(MAX_LIST_VIEWPORTS);
        // SAFETY: caller's `count` viewports (`n <= count`).
        let slice = unsafe { core::slice::from_raw_parts(viewports, n) };
        for (dst, v) in s.vp[..n].iter_mut().zip(slice.iter()) {
            *dst = [v.TopLeftX, v.TopLeftY, v.Width, v.Height];
        }
        s.vp_count = n as u8;
    }
    /// # Safety
    /// `combiners` is null or points to two `i32` combiners.
    pub unsafe fn note_shading_rate(list: *mut c_void, rate: i32, combiners: *const i32) {
        if list.is_null() || internal() || !LIST_VRS_EVER.load(Acquire) {
            return;
        }
        let Some(s) = find_list_vrs(list, false).filter(|s| s.active) else { return };
        s.rate = rate;
        s.combiners = if combiners.is_null() {
            [0, 0]
        } else {
            // SAFETY: caller's two combiners.
            unsafe { [*combiners, *combiners.add(1)] }
        };
    }
    pub fn note_shading_image(list: *mut c_void, image: *mut c_void) {
        if list.is_null() || internal() || !LIST_VRS_EVER.load(Acquire) {
            return;
        }
        if let Some(s) = find_list_vrs(list, false).filter(|s| s.active) {
            s.image = image as usize;
        }
    }

    type SetRateFn = unsafe extern "system" fn(*mut c_void, i32, *const i32);
    type SetImageFn = unsafe extern "system" fn(*mut c_void, *mut c_void);

    /// Scoped RAII guard that binds the eye-tracked shading-rate image for a single fullscreen draw
    /// (`RenderLightsIntegrate`, `ScreenSpaceRain`, `RenderShadowmask`, `ScreenSpaceHeatHaze`,
    /// `ApplyBloomAndTonemapping`) and restores the list's exact engine-side shading rate and image on drop.
    pub struct LightsVrsGuard {
        list: *mut c_void,
        set_rate: Option<SetRateFn>,
        set_image: Option<SetImageFn>,
        saved_rate: i32,
        saved_combiners: [i32; 2],
        saved_image: *mut c_void,
    }
    impl LightsVrsGuard {
        pub fn active(&self) -> bool {
            self.set_rate.is_some()
        }
    }
    impl Drop for LightsVrsGuard {
        fn drop(&mut self) {
            if let (Some(set_rate), Some(set_image)) = (self.set_rate, self.set_image) {
                // SAFETY: original command-list vtable pointers restoring the engine's exact state.
                unsafe {
                    set_image(self.list, self.saved_image);
                    set_rate(self.list, self.saved_rate, self.saved_combiners.as_ptr());
                }
            }
        }
    }

    /// Wraps eligible pre-DLSS fullscreen triangle draws (`RenderLightsIntegrate`, `ScreenSpaceRain`,
    /// `RenderShadowmask`, `ScreenSpaceHeatHaze`) with eye-tracked VRS.
    ///
    /// # Safety
    /// `list` is a live graphics command list being recorded on this thread; `set_rate_addr` and `set_image_addr`
    /// are its original `RSSetShadingRate` / `RSSetShadingRateImage` vtable addresses.
    pub unsafe fn begin_lights_draw(
        list: *mut c_void,
        node: u32,
        vertices: u32,
        instances: u32,
        set_rate_addr: usize,
        set_image_addr: usize,
    ) -> LightsVrsGuard {
        let mut guard = LightsVrsGuard {
            list,
            set_rate: None,
            set_image: None,
            saved_rate: 0,
            saved_combiners: [0, 0],
            saved_image: core::ptr::null_mut(),
        };
        if !matches!(
            node,
            RENDER_LIGHTS_INTEGRATE_NODE
                | SCREEN_SPACE_RAIN_NODE
                | RENDER_SHADOWMASK_NODE
                | SCREEN_SPACE_HEAT_HAZE_NODE
        ) || vertices != 3
            || instances != 1
            || list.is_null()
            || set_rate_addr == 0
            || set_image_addr == 0
            || internal()
        {
            return guard;
        }
        let mode = CyberpunkVR_RateFoveationLights.load(Relaxed);
        let screen_mask = CyberpunkVR_RateFoveationScreenPasses.load(Relaxed);
        if !screen_vrs_active(mode, screen_mask) || !WANTED.load(Relaxed) || PASS_STATE.load(Acquire) != 1 {
            return guard;
        }
        let Some((vp0, saved_rate, saved_combiners, saved_image)) = find_list_vrs(list, false)
            .filter(|s| s.active && s.known && s.vp_count == 1)
            .and_then(|s| viewport_to_u32(s.vp[0]).map(|vp0| (vp0, s.rate, s.combiners, s.image)))
        else {
            return guard;
        };
        let Some((resource, eye)) = ({
            let g = LAST_IMAGE.lock().unwrap_or_else(|p| p.into_inner());
            g.as_ref().map(|f| (f.resource.clone(), f.eye))
        }) else {
            return guard;
        };
        let raw = resource.as_raw();
        if raw as usize != IMAGE.load(Relaxed) || eye != crate::engine_stereo::eye_size() {
            return guard;
        }
        let [vp_x, vp_y, vp_w, vp_h] = vp0;
        let Some((slot, rate, combiners)) =
            screen_vrs_params(node, mode, screen_mask, vp_x, vp_y, vp_w, vp_h, eye)
        else {
            return guard;
        };
        // SAFETY: live command list; retain the foveated shading-rate image for GPU lifetime.
        let kept = unsafe { ID3D12GraphicsCommandList::from_raw_borrowed(&list) }
            .is_some_and(|l| cvr_gpu::command_resources::keep(l, &[raw]));
        if !kept {
            return guard;
        }
        // SAFETY: validated non-zero original vtable pointers for this command list.
        let set_rate: SetRateFn = unsafe { core::mem::transmute(set_rate_addr) };
        let set_image: SetImageFn = unsafe { core::mem::transmute(set_image_addr) };
        guard.set_rate = Some(set_rate);
        guard.set_image = Some(set_image);
        guard.saved_rate = saved_rate;
        guard.saved_combiners = saved_combiners;
        guard.saved_image = saved_image as *mut c_void;
        // SAFETY: original setters with retained shading-rate image and valid rate/combiners.
        unsafe {
            set_image(list, raw);
            set_rate(list, rate, combiners.as_ptr());
        }
        if slot == 0 {
            CyberpunkVR_RateFoveationLightsDraws.fetch_add(1, Relaxed);
        } else if let Some(counter) = CyberpunkVR_RateFoveationScreenDraws.get(slot - 1) {
            counter.fetch_add(1, Relaxed);
        }
        if CyberpunkVR_RateFoveationProbe.load(Relaxed) == 3 {
            let key = (node, 0x1000000, 0x1000000, true);
            let mut logged = LOGGED.lock().unwrap_or_else(|p| p.into_inner());
            if logged.len() < 64 && !logged.contains(&key) {
                logged.push(key);
                cvr_host::log!(
                    "[rate-foveation] screen vrs draw node=0x{:X} slot {} rate {} combiners {:?}\n",
                    node,
                    slot,
                    rate,
                    combiners
                );
            }
        }
        guard
    }

    /// Wraps eligible full-output `ApplyBloomAndTonemapping` (`0x3583490`) fullscreen draws with the dedicated
    /// post-DLSS output-resolution eye-tracked shading-rate image.
    ///
    /// # Safety
    /// `list` is a live graphics command list being recorded on this thread; `set_rate_addr` and `set_image_addr`
    /// are its original `RSSetShadingRate` / `RSSetShadingRateImage` vtable addresses.
    pub unsafe fn begin_bloom_draw(
        list: *mut c_void,
        node: u32,
        count: u32,
        instances: u32,
        indexed: bool,
        set_rate_addr: usize,
        set_image_addr: usize,
    ) -> LightsVrsGuard {
        let mut guard = LightsVrsGuard {
            list,
            set_rate: None,
            set_image: None,
            saved_rate: 0,
            saved_combiners: [0, 0],
            saved_image: core::ptr::null_mut(),
        };
        if node != APPLY_BLOOM_AND_TONEMAPPING_NODE
            || list.is_null()
            || set_rate_addr == 0
            || set_image_addr == 0
            || internal()
        {
            return guard;
        }
        let probe = CyberpunkVR_RateFoveationProbe.load(Relaxed) == 3;
        let screen_mask = CyberpunkVR_RateFoveationScreenPasses.load(Relaxed);
        let active = WANTED.load(Relaxed)
            && PASS_STATE.load(Acquire) == 1
            && (screen_mask & SCREEN_PASS_BLOOM_TONEMAP) != 0;
        if !probe && !active {
            return guard;
        }
        let Some((vp0, saved_rate, saved_combiners, saved_image)) = find_list_vrs(list, false)
            .filter(|s| s.active && s.known && s.vp_count == 1)
            .and_then(|s| viewport_to_u32(s.vp[0]).map(|vp0| (vp0, s.rate, s.combiners, s.image)))
        else {
            return guard;
        };
        let [vp_x, vp_y, vp_w, vp_h] = vp0;
        if probe {
            let key = (vp_x, vp_y, vp_w, vp_h, count, indexed);
            let mut logged = BLOOM_LOGGED.lock().unwrap_or_else(|p| p.into_inner());
            if logged.len() < 32 && !logged.contains(&key) {
                logged.push(key);
                cvr_host::log!(
                    "[rate-foveation] bloom draw vp=({},{},{}x{}) count={} indexed={}\n",
                    vp_x,
                    vp_y,
                    vp_w,
                    vp_h,
                    count,
                    indexed as i32
                );
            }
        }
        if !active {
            return guard;
        }
        if instances != 1 || !matches!(count, 3 | 4 | 6) {
            return guard;
        }
        let render_eye = crate::engine_stereo::eye_size();
        let (lw, lh) = crate::engine_stereo::launcher_size();
        let launcher_eye = if lw > 0 && lh > 0 { (lw as u32, lh as u32) } else { (0, 0) };
        if let Some(cand) = observe_post_eye_candidate(vp_x, vp_y, vp_w, vp_h, render_eye, launcher_eye) {
            // Monotonic max when launcher_eye is unknown so smaller mips never clobber the full-output eye size.
            let packed = pack_eye(cand);
            let cur = OBSERVED_POST_EYE.load(Relaxed);
            let (cur_w, cur_h) = if cur != 0 { ((cur >> 32) as u32, cur as u32) } else { (0, 0) };
            if (launcher_eye.0 > 0 && launcher_eye.1 > 0) || (cand.0 >= cur_w && cand.1 >= cur_h) {
                OBSERVED_POST_EYE.store(packed, Relaxed);
            }
        }
        let Some((resource, out_eye)) = ({
            let g = POST_IMAGE.lock().unwrap_or_else(|p| p.into_inner());
            g.as_ref().map(|f| (f.resource.clone(), f.eye))
        }) else {
            return guard;
        };
        let Some((rate, combiners)) = bloom_vrs_params(screen_mask, vp_x, vp_y, vp_w, vp_h, out_eye) else {
            return guard;
        };
        let raw = resource.as_raw();
        // SAFETY: live command list; retain the dedicated post-DLSS shading-rate image for GPU lifetime.
        let kept = unsafe { ID3D12GraphicsCommandList::from_raw_borrowed(&list) }
            .is_some_and(|l| cvr_gpu::command_resources::keep(l, &[raw]));
        if !kept {
            return guard;
        }
        // SAFETY: validated non-zero original vtable pointers for this command list.
        let set_rate: SetRateFn = unsafe { core::mem::transmute(set_rate_addr) };
        let set_image: SetImageFn = unsafe { core::mem::transmute(set_image_addr) };
        guard.set_rate = Some(set_rate);
        guard.set_image = Some(set_image);
        guard.saved_rate = saved_rate;
        guard.saved_combiners = saved_combiners;
        guard.saved_image = saved_image as *mut c_void;
        // SAFETY: original setters with retained shading-rate image and valid rate/combiners.
        unsafe {
            set_image(list, raw);
            set_rate(list, rate, combiners.as_ptr());
        }
        CyberpunkVR_RateFoveationBloomDraws[indexed as usize].fetch_add(1, Relaxed);
        guard
    }

    /// Diagnostic (probe 3): distinct mismatched-viewport VRS guards logged once per `(node, vp, eye, single_pass)`.
    static MISMATCH_LOGGED: Mutex<Vec<(u32, [i32; 4], (u32, u32), bool)>> = Mutex::new(Vec::new());
    fn log_mismatch_once(node: u32, vp: &[f32; 4], eye: (u32, u32), single_pass: bool) {
        let q = vp.map(|x| if x.is_finite() { x.clamp(-99999.0, 99999.0) as i32 } else { i32::MIN });
        let key = (node, q, eye, single_pass);
        let mut logged = MISMATCH_LOGGED.lock().unwrap_or_else(|p| p.into_inner());
        if logged.len() < 64 && !logged.contains(&key) {
            logged.push(key);
            cvr_host::log!(
                "[rate-foveation] mismatch guard node=0x{:X} vp=({},{},{}x{}) eye={}x{} sp={}\n",
                node,
                q[0],
                q[1],
                q[2],
                q[3],
                eye.0,
                eye.1,
                single_pass as i32
            );
        }
    }

    /// Returns `true` when `bound_image` is the actively foveated pre-DLSS shading-rate image,
    /// `combiners[1]` samples it (`!= PASSTHROUGH`), and at least one active viewport in `viewports`
    /// does not match the foveated eye/SBS dimensions. Used by `single_pass.rs` before `apply_input`.
    pub fn mismatched_d3d_viewports(
        bound_image: usize,
        combiners: [i32; 2],
        viewports: &[D3D12_VIEWPORT],
    ) -> bool {
        if CyberpunkVR_RateFoveationViewportGuard.load(Relaxed) == 0
            || !WANTED.load(Relaxed)
            || combiners[1] == 0
            || bound_image == 0
            || viewports.is_empty()
        {
            return false;
        }
        let Some(eye) = read_foveated_eye_for(bound_image) else {
            return false;
        };
        let mut fallback: Option<(u32, u32)> = None;
        for v in viewports {
            if v.Width == 0.0 && v.Height == 0.0 {
                continue;
            }
            let vp = [v.TopLeftX, v.TopLeftY, v.Width, v.Height];
            if viewport_matches_foveated_eye_f32(vp, eye) {
                continue;
            }
            let cur = *fallback.get_or_insert_with(crate::engine_stereo::eye_size);
            if cur != eye && cur.0 > 0 && cur.1 > 0 && viewport_matches_foveated_eye_f32(vp, cur) {
                continue;
            }
            CyberpunkVR_RateFoveationMismatchGuards.fetch_add(1, Relaxed);
            if CyberpunkVR_RateFoveationProbe.load(Relaxed) == 3 {
                log_mismatch_once(crate::list_detours::Context::read().node(), &vp, eye, true);
            }
            return true;
        }
        false
    }

    /// Scoped RAII guard that neutralizes screen-space VRS image lookup on a native draw whose
    /// viewport does not match the foveated pre-DLSS shading-rate image, restoring the list's
    /// exact engine-side shading rate and combiners on drop.
    pub struct MismatchVrsGuard {
        list: *mut c_void,
        set_rate: Option<SetRateFn>,
        saved_rate: i32,
        saved_combiners: [i32; 2],
    }
    impl Drop for MismatchVrsGuard {
        fn drop(&mut self) {
            if let Some(set_rate) = self.set_rate {
                // SAFETY: original command-list vtable pointer restoring the engine's exact state.
                unsafe { set_rate(self.list, self.saved_rate, self.saved_combiners.as_ptr()) };
            }
        }
    }

    /// Wraps a native draw when the foveated pre-DLSS shading-rate image is bound to a mismatched viewport.
    ///
    /// # Safety
    /// `list` is a live graphics command list being recorded on this thread; `set_rate_addr` is its
    /// original `RSSetShadingRate` vtable address.
    pub unsafe fn begin_mismatch_guard(
        list: *mut c_void,
        node: u32,
        set_rate_addr: usize,
    ) -> MismatchVrsGuard {
        let mut guard = MismatchVrsGuard {
            list,
            set_rate: None,
            saved_rate: 0,
            saved_combiners: [0, 0],
        };
        if CyberpunkVR_RateFoveationViewportGuard.load(Relaxed) == 0
            || !WANTED.load(Relaxed)
            || list.is_null()
            || set_rate_addr == 0
            || internal()
            || FOVEATED_IMAGE.load(Acquire) == 0
        {
            return guard;
        }
        let Some(s) = find_list_vrs(list, false) else {
            return guard;
        };
        if !s.active || !s.known || s.combiners[1] == 0 || s.vp_count == 0 {
            return guard;
        }
        let Some(eye) = read_foveated_eye_for(s.image) else {
            return guard;
        };
        let vps = &s.vp[..s.vp_count as usize];
        let mut mismatch = first_mismatched_foveated_viewport(s.image, s.image, s.combiners, vps, eye, eye);
        if mismatch.is_some() {
            let cur = crate::engine_stereo::eye_size();
            if cur != eye && cur.0 > 0 && cur.1 > 0 {
                mismatch = first_mismatched_foveated_viewport(s.image, s.image, s.combiners, vps, eye, cur);
            }
        }
        let Some(bad_vp) = mismatch else {
            return guard;
        };
        // SAFETY: validated non-zero original vtable pointer for this command list.
        let set_rate: SetRateFn = unsafe { core::mem::transmute(set_rate_addr) };
        guard.set_rate = Some(set_rate);
        guard.saved_rate = s.rate;
        guard.saved_combiners = s.combiners;
        let (safe_rate, safe_combiners) = sanitized_vrs_state(s.rate, s.combiners);
        // SAFETY: original setter neutralizing the mismatched shading-rate image lookup.
        unsafe { set_rate(list, safe_rate, safe_combiners.as_ptr()) };
        CyberpunkVR_RateFoveationMismatchGuards.fetch_add(1, Relaxed);
        if CyberpunkVR_RateFoveationProbe.load(Relaxed) == 3 {
            log_mismatch_once(node, &bad_vp, eye, false);
        }
        guard
    }

    /// Packed `(eye_w << 32) | eye_h` of the last successfully foveated shading-rate image; cleared on `!WANTED`,
    /// new `IMAGE` pointer, blocked barrier, failure, or fallback. Only `tick()` promotes it into `SKIP_STATE`.
    static LAST_RECORDED_EYE: AtomicU64 = AtomicU64::new(0);
    /// Packed `(SkipStage, ticks_in_stage)` latched at `tick()` boundaries and disarmed atomically on transitions.
    static SKIP_STATE: AtomicU32 = AtomicU32::new(0);

    fn skip_stage() -> SkipStage {
        unpack_skip_state(SKIP_STATE.load(Acquire)).0
    }

    fn disarm_skip() {
        LAST_RECORDED_EYE.store(0, Relaxed);
        let _ = SKIP_STATE.fetch_update(AcqRel, Acquire, |cur| Some(disarm_skip_state(cur)));
    }

    fn skip_engine_compute_eligible(wanted: bool) -> bool {
        let eye = crate::engine_stereo::eye_size();
        let eye_matched = eye.0 != 0 && eye.1 != 0 && LAST_RECORDED_EYE.load(Relaxed) == pack_eye(eye);
        skip_engine_compute(
            CyberpunkVR_RateFoveationSkipCompute.load(Relaxed) != 0,
            wanted,
            PASS_STATE.load(Acquire) == 1,
            IMAGE.load(Relaxed) != 0,
            eye_matched,
            crate::engine_vrs::cutoff(),
            // TODO: remove `hlsl_for(...)` guard once `rate_foveation_cs.dxil` is rebuilt via `cargo xtask shaders`.
            cvr_gpu::dxil::hlsl_for(cvr_gpu::dxil::RATE_FOVEATION_CS),
        )
    }

    fn live_skip_permitted() -> bool {
        CyberpunkVR_RateFoveationSkipCompute.load(Relaxed) != 0
            && WANTED.load(Relaxed)
            && !(crate::engine_vrs::cutoff() > 0.0)
            && PASS_STATE.load(Acquire) == 1
            && IMAGE.load(Relaxed) != 0
            && cvr_gpu::dxil::hlsl_for(cvr_gpu::dxil::RATE_FOVEATION_CS)
    }

    fn apply_prepare_skip(list: *mut c_void, stage: SkipStage) -> bool {
        if !may_be_marked(list) {
            if stage != SkipStage::Off {
                disarm_skip();
            }
            return false;
        }
        let mut guard = MARKS.lock().unwrap_or_else(|p| p.into_inner());
        let mark_unblocked = guard
            .as_ref()
            .and_then(|m| m.get(&(list as usize)))
            .is_some_and(|mark| !mark.blocked);
        match decide_prepare_skip(stage, mark_unblocked) {
            PrepareSkipAction::RunEngine => {
                if stage != SkipStage::Off {
                    disarm_skip();
                }
                false
            }
            PrepareSkipAction::SkipAndFoveate => {
                if let Some(mark) = guard.as_mut().and_then(|m| m.get_mut(&(list as usize))) {
                    mark.skipped = true;
                }
                true
            }
            PrepareSkipAction::SkipAndForce1x1 => {
                if let Some(mark) = guard.as_mut().and_then(|m| m.get_mut(&(list as usize))) {
                    mark.skipped = true;
                    mark.force_1x1 = true;
                }
                true
            }
        }
    }

    /// Returns `true` if `list`'s engine `Dispatch` inside `ComputeShadingRateImage` or `PrepareShadingRateImage`
    /// should be skipped because `RATE_FOVEATION_CS` will overwrite the entire rate image cleanly (`mode.w = 1`).
    ///
    /// Uses the frame-latched 4-stage `SKIP_STATE` (`Off -> Arming -> FullSkip -> Draining -> Off`) so parallel
    /// worker recording order (`Prepare` before `Compute`) and live toggles never run engine `Prepare` against a
    /// skipped `Compute`.
    pub fn should_skip_dispatch(list: *mut c_void, node: u32) -> bool {
        if (node != COMPUTE_SHADING_RATE_IMAGE_NODE && node != PREPARE_SHADING_RATE_IMAGE_NODE)
            || list.is_null()
            || internal()
        {
            return false;
        }
        let mut stage = skip_stage();
        if stage == SkipStage::Off {
            return false;
        }
        if matches!(stage, SkipStage::Arming | SkipStage::FullSkip) && !live_skip_permitted() {
            disarm_skip();
            stage = skip_stage();
            if stage == SkipStage::Off {
                return false;
            }
        }
        if node == COMPUTE_SHADING_RATE_IMAGE_NODE {
            if !should_skip_compute(stage) {
                return false;
            }
            CyberpunkVR_RateFoveationSkippedDispatches.fetch_add(1, Relaxed);
            return true;
        }
        if !apply_prepare_skip(list, stage) {
            return false;
        }
        CyberpunkVR_RateFoveationSkippedDispatches.fetch_add(1, Relaxed);
        true
    }
    /// Lists that moved the image into UNORDERED_ACCESS (they write it) this recording, with its state since.
    #[derive(Clone, Copy)]
    struct Mark {
        state: D3D12_RESOURCE_STATES,
        blocked: bool,
        /// `PrepareShadingRateImage`'s engine dispatch was skipped on this list; `record()` must overwrite every tile.
        skipped: bool,
        /// `Compute` was skipped before a mid-frame disable/toggle: force a clean full-grid `1x1` overwrite.
        force_1x1: bool,
        /// The image the list moved into UNORDERED_ACCESS (the engine may make a new one at a resolution change).
        image: usize,
    }
    static MARKS: Mutex<Option<FastMap<usize, Mark>>> = Mutex::new(None);
    /// Lock-free fast-path for the currently marked VRS-image command list:
    /// `0` = none, `list_ptr` = single active marked list, `usize::MAX` = 2+ marked lists.
    static MARKED_LIST: AtomicUsize = AtomicUsize::new(0);

    fn sync_marked_list(marks: &FastMap<usize, Mark>) {
        let next = match marks.len() {
            0 => 0,
            1 => *marks.keys().next().unwrap_or(&0),
            _ => usize::MAX,
        };
        MARKED_LIST.store(next, Release);
    }

    fn may_be_marked(list: *mut c_void) -> bool {
        let ml = MARKED_LIST.load(Acquire);
        ml != 0 && (ml == usize::MAX || ml == list as usize)
    }

    /// Clears any pending VRS-image mark on `list` when the list is `Reset()` (never on `ClearState()`).
    pub fn clear_mark(list: *mut c_void) {
        if list.is_null() || internal() || !may_be_marked(list) {
            return;
        }
        let mut guard = MARKS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(marks) = guard.as_mut() {
            if marks.remove(&(list as usize)).is_some() {
                sync_marked_list(marks);
            }
        }
    }

    /// UAV slots for the engine's images: one is rewritten only when a sixteenth new image arrives.
    const SLOTS: usize = 16;
    const POST_RING: usize = 8;
    const POST_UAV_SLOTS: usize = 16;
    struct Pass {
        root: ID3D12RootSignature,
        pso: ID3D12PipelineState,
        heap: ID3D12DescriptorHeap,
        /// The images given a UAV (slot i of the heap), oldest replaced first.
        images: [Option<ID3D12Resource>; SLOTS],
        next: usize,
        /// Dedicated ring of post-DLSS output-res shading-rate images: `(resource, tiles, heap_uav_slot)`.
        post_images: [Option<(ID3D12Resource, (u32, u32), usize)>; POST_RING],
        post_next: usize,
        /// Rotating UAV descriptor slot cursor within `SLOTS..SLOTS + POST_UAV_SLOTS` so resize never overwrites a live descriptor.
        post_uav_next: usize,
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

    /// Tick: once a frame; whether the pass is wanted and advances the frame-latched compute-skip stage.
    pub fn tick(vrs_mode: i32) {
        let hidden = crate::used_moved_exports_rest::CyberpunkVR_HiddenAreaEnabled.load(Relaxed) != 0;
        // SAFETY: a plain getter of the plugin.
        let menu = unsafe { GetMenuMode() } != 0 && !crate::menu_lobby::cvr_menu_lobby_world_shown();
        let wanted = CyberpunkVR_RateFoveation.load(Relaxed) != 0
            && crate::engine_stereo::enabled()
            && pass_wanted(vrs_mode, crate::engine_vrs::cutoff(), hidden, lights_mode(), hidden_skip_compute_active())
            && !menu;
        WANTED.store(wanted, Release);
        if !wanted {
            LAST_RECORDED_EYE.store(0, Relaxed);
            clear_foveated_image();
        }
        let eligible = skip_engine_compute_eligible(wanted);
        let _ = SKIP_STATE.fetch_update(AcqRel, Acquire, |cur| Some(advance_skip_state(cur, eligible)));
        if !wanted || !lights_tracking() {
            let mut g = LAST_IMAGE.lock().unwrap_or_else(|p| p.into_inner());
            *g = None;
        }
        if !wanted || !post_vrs_wanted() {
            let mut g = POST_IMAGE.lock().unwrap_or_else(|p| p.into_inner());
            *g = None;
        }
        probe_tick();
    }

    /// The engine bound a rate image (RSSetShadingRateImage) on MAIN.
    pub fn note_image(image: *mut c_void) {
        if !image.is_null() && WANTED.load(Relaxed) && IMAGE.load(Relaxed) != image as usize {
            IMAGE.store(image as usize, Release);
            // Disarm engine-compute skip (draining safely if FullSkip) so a newly allocated rate texture initializes cleanly.
            disarm_skip();
            clear_foveated_image();
            count(3);
        }
    }

    fn is_rate_image_resource(resource: usize) -> bool {
        if resource == 0 {
            return false;
        }
        let raw = resource as *mut c_void;
        // SAFETY: live D3D12 resource observed in ResourceBarrier on the recording thread.
        let Some(res) = (unsafe { ID3D12Resource::from_raw_borrowed(&raw) }) else {
            return false;
        };
        // SAFETY: querying immutable resource description.
        let d = unsafe { res.GetDesc() };
        d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
            && d.Format == DXGI_FORMAT_R8_UINT
            && d.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
            && d.DepthOrArraySize == 1
            && d.MipLevels == 1
            && d.Width > 0
            && d.Width <= 2048
            && d.Height > 0
            && d.Height <= 2048
    }

    /// The list's barriers after the original: the list that moves the image into UNORDERED_ACCESS writes it and is
    /// marked; the image's state is followed on a marked list. Also discovers newly reallocated `R8_UINT` UAV rate
    /// textures directly inside `PrepareShadingRateImage` (`0x33E8A30`) before `Dispatch` so an unchanged-resolution
    /// reallocation never runs engine `Prepare` against a skipped `Compute`.
    ///
    /// # Safety
    /// `barriers` holds `count` barriers.
    pub unsafe fn note_barriers(list: *mut c_void, count: u32, barriers: *const D3D12_RESOURCE_BARRIER) {
        let probe = CyberpunkVR_RateFoveationProbe.load(Relaxed) == 3;
        let active_interest = || WANTED.load(Relaxed) || skip_stage() != SkipStage::Off || MARKED_LIST.load(Acquire) != 0;
        if barriers.is_null() || (!probe && !active_interest()) || internal() {
            return;
        }
        if probe {
            // SAFETY: the caller's barriers.
            unsafe { log_image_barriers(list, count, barriers) };
        }
        if !active_interest() {
            return;
        }
        let mut image = IMAGE.load(Relaxed);
        let mut checked_prepare_ctx: Option<bool> = None;
        for i in 0..count as usize {
            // SAFETY: the caller's barriers.
            let b = unsafe { &*barriers.add(i) };
            if b.Type != D3D12_RESOURCE_BARRIER_TYPE_TRANSITION {
                continue;
            }
            // SAFETY: a transition's union member and its pointer's bits.
            let t = unsafe { &b.Anonymous.Transition };
            let resource: usize = unsafe { core::mem::transmute_copy(&t.pResource) };
            let split = b.Flags.0 & (D3D12_RESOURCE_BARRIER_FLAG_BEGIN_ONLY.0 | D3D12_RESOURCE_BARRIER_FLAG_END_ONLY.0) != 0;
            if resource != image {
                if split
                    || t.StateAfter != D3D12_RESOURCE_STATE_UNORDERED_ACCESS
                    || !(WANTED.load(Relaxed) || skip_stage() != SkipStage::Off)
                {
                    continue;
                }
                let in_prepare = *checked_prepare_ctx.get_or_insert_with(|| {
                    let ctx = crate::list_detours::Context::read();
                    ctx.side == 0 && ctx.node() == PREPARE_SHADING_RATE_IMAGE_NODE
                });
                if !in_prepare || !is_rate_image_resource(resource) {
                    continue;
                }
                IMAGE.store(resource, Release);
                disarm_skip();
                clear_foveated_image();
                self::count(3);
                image = resource;
            }
            let mut guard = MARKS.lock().unwrap_or_else(|p| p.into_inner());
            let marks = guard.get_or_insert_with(cvr_host::fast::fast_map);
            match marks.get_mut(&(list as usize)) {
                Some(mark) if split => {
                    mark.blocked = true;
                    disarm_skip();
                }
                Some(mark) => {
                    mark.state = t.StateAfter;
                    mark.image = image;
                }
                None if (WANTED.load(Relaxed) || skip_stage() != SkipStage::Off)
                    && !split
                    && t.StateAfter == D3D12_RESOURCE_STATE_UNORDERED_ACCESS =>
                {
                    marks.insert(
                        list as usize,
                        Mark { state: t.StateAfter, blocked: false, skipped: false, force_1x1: false, image },
                    );
                    sync_marked_list(marks);
                }
                None => {}
            }
        }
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
        if !may_be_marked(list) || groups.is_null() || internal() {
            return;
        }
        let image = IMAGE.load(Relaxed);
        let mut touches = false;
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
                touches |= resource == image;
            }
        }
        if touches {
            let mut guard = MARKS.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(mark) = guard.as_mut().and_then(|m| m.get_mut(&(list as usize))) {
                mark.blocked = true;
                disarm_skip();
            }
        }
    }

    /// A draw on `list`: one recorded after the image's write on the list that wrote it reads the image unfoveated.
    pub fn note_draw(list: *mut c_void) {
        let ml = MARKED_LIST.load(Acquire);
        if ml == 0 || internal() {
            return;
        }
        if ml != usize::MAX {
            if ml == list as usize {
                count(4);
            }
            return;
        }
        let guard = MARKS.lock().unwrap_or_else(|p| p.into_inner());
        if guard.as_ref().is_some_and(|m| m.contains_key(&(list as usize))) {
            count(4);
        }
    }

    /// Before the list's Close: the pass at its end when its dispatch wrote the image.
    pub fn before_close(list: *mut c_void) {
        if !may_be_marked(list) || internal() {
            return;
        }
        let mark = {
            let mut guard = MARKS.lock().unwrap_or_else(|p| p.into_inner());
            guard.as_mut().and_then(|marks| {
                let removed = marks.remove(&(list as usize));
                if removed.is_some() {
                    sync_marked_list(marks);
                }
                removed
            })
        };
        let Some(mark) = mark else { return };
        if mark.blocked {
            if mark.skipped {
                cvr_host::log!("[rate-foveation] warning: blocked barrier after skipped engine compute on list {:#x}; disarming skip\n", list as usize);
            }
            disarm_skip();
            clear_foveated_image();
            *LAST_IMAGE.lock().unwrap_or_else(|p| p.into_inner()) = None;
            *POST_IMAGE.lock().unwrap_or_else(|p| p.into_inner()) = None;
            count(1);
            return;
        }
        // SAFETY: the engine's live list, being recorded on this thread.
        let Some(l) = (unsafe { ID3D12GraphicsCommandList::from_raw_borrowed(&list) }) else { return };
        if !record(l, mark.state, mark.image, mark.skipped, mark.force_1x1) {
            disarm_skip();
            clear_foveated_image();
            *LAST_IMAGE.lock().unwrap_or_else(|p| p.into_inner()) = None;
            *POST_IMAGE.lock().unwrap_or_else(|p| p.into_inner()) = None;
            count(2);
        }
    }

    /// Clears cached post-DLSS output-resolution shading-rate state on swapchain resize / recreation.
    pub fn invalidate_output_size() {
        OBSERVED_POST_EYE.store(0, Relaxed);
        *POST_IMAGE.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    /// Release D3D12 COM objects (PSO, root signature, descriptor heap, cached rate images, readback probe)
    /// explicitly on OpenXR shutdown so driver teardown never sees stale references after DLL unload.
    pub fn shutdown() {
        WANTED.store(false, Release);
        IMAGE.store(0, Release);
        LAST_RECORDED_EYE.store(0, Relaxed);
        SKIP_STATE.store(0, Release);
        PASS_STATE.store(0, Release);
        PASS_INFO.store(0, Release);
        *LAST_IMAGE.lock().unwrap_or_else(|p| p.into_inner()) = None;
        if let Some(m) = MARKS.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
            m.clear();
            sync_marked_list(m);
        }
        *PROBE.lock().unwrap_or_else(|p| p.into_inner()) = None;
        *PASS.lock().unwrap_or_else(|p| p.into_inner()) = None;
        *POST_IMAGE.lock().unwrap_or_else(|p| p.into_inner()) = None;
        OBSERVED_POST_EYE.store(0, Relaxed);
        BLOOM_LOGGED.lock().unwrap_or_else(|p| p.into_inner()).clear();
        clear_foveated_image();
        MISMATCH_LOGGED.lock().unwrap_or_else(|p| p.into_inner()).clear();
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
                    NumDescriptors: (SLOTS + POST_UAV_SLOTS) as u32,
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
                images: Default::default(),
                next: 0,
                post_images: Default::default(),
                post_next: 0,
                post_uav_next: 0,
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

    fn record(
        list: &ID3D12GraphicsCommandList,
        state: D3D12_RESOURCE_STATES,
        image: usize,
        forced_overwrite: bool,
        force_1x1: bool,
    ) -> bool {
        let image_raw = image as *mut c_void;
        // SAFETY: the engine's image, alive while it binds it (the pass takes its own reference below).
        let Some(image) = (unsafe { ID3D12Resource::from_raw_borrowed(&image_raw) }) else { return false };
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
        let (k, valid_eye) = if force_1x1 {
            (fallback_overwrite_constants((d.Width as u32, d.Height), pass.tile), false)
        } else {
            match constants_with_gaze((d.Width as u32, d.Height), pass.tile, eye, &vrs, pass.additional, axes, gaze, hidden) {
                Some(mut k) => {
                    if forced_overwrite {
                        k.mode[3] = 1;
                    }
                    (k, eye.0 != 0 && eye.1 != 0)
                }
                None if forced_overwrite => (fallback_overwrite_constants((d.Width as u32, d.Height), pass.tile), false),
                None => {
                    disarm_skip();
                    clear_foveated_image();
                    *LAST_IMAGE.lock().unwrap_or_else(|p| p.into_inner()) = None;
                    *POST_IMAGE.lock().unwrap_or_else(|p| p.into_inner()) = None;
                    return true;
                }
            }
        };
        // SAFETY (whole block): the live device objects, the engine's image and its list being recorded.
        unsafe {
            let slot = match pass.images.iter().position(|i| i.as_ref().map(Interface::as_raw) == Some(image_raw)) {
                Some(slot) => slot,
                None => {
                    let slot = pass.next;
                    pass.next = (pass.next + 1) % SLOTS;
                    pass.images[slot] = None;
                    slot
                }
            };
            let cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: pass.heap.GetCPUDescriptorHandleForHeapStart().ptr + slot * pass.stride as usize,
            };
            let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
                ptr: pass.heap.GetGPUDescriptorHandleForHeapStart().ptr + (slot * pass.stride as usize) as u64,
            };
            if pass.images[slot].is_none() {
                let mut device: Option<ID3D12Device> = None;
                if list.GetDevice(&mut device).is_err() {
                    return false;
                }
                let Some(device) = device else { return false };
                let view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R8_UINT,
                    ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                };
                device.CreateUnorderedAccessView(image, None, Some(&view), cpu);
                pass.images[slot] = Some(image.clone());
            }
            let keep = [pass.heap.as_raw(), pass.root.as_raw(), pass.pso.as_raw(), image_raw];
            if !cvr_gpu::command_resources::keep(list, &keep) {
                return false;
            }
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
        // Build dedicated post-DLSS output-res rate image in the same pass while root/PSO/heap remain bound.
        // Requires HLSL shader (mode.w overwrite) and DIRECT command list (SHADING_RATE_SOURCE barrier).
        // TODO: remove `hlsl_for(...)` guard once `rate_foveation_cs.dxil` is rebuilt via `cargo xtask shaders`.
        let post_built: Option<(ID3D12Resource, (u32, u32))> = if !force_1x1
            && valid_eye
            && post_vrs_wanted()
            && cvr_gpu::dxil::hlsl_for(cvr_gpu::dxil::RATE_FOVEATION_CS)
            // SAFETY: querying immutable command-list type on the live recording list.
            && unsafe { list.GetType() } == D3D12_COMMAND_LIST_TYPE_DIRECT
        {
            // Always use a dedicated SHADING_RATE_SOURCE ring (even when out_eye == eye at native/DLAA) so we never alias the game-owned pre-DLSS rate image across post-DLSS barriers.
            resolve_post_eye().and_then(|out_eye| {
                let post_tiles = ((out_eye.0.saturating_mul(2)).div_ceil(pass.tile), out_eye.1.div_ceil(pass.tile));
                let (post_axes, post_hidden) = eyes(out_eye);
                let mut post_k = constants_with_gaze(
                    post_tiles,
                    pass.tile,
                    out_eye,
                    &vrs,
                    pass.additional,
                    post_axes,
                    gaze,
                    post_hidden,
                )?;
                post_k.mode[3] = 1; // forced overwrite (no engine image to merge)
                let idx = pass.post_next;
                let need_alloc = pass.post_images[idx]
                    .as_ref()
                    .is_none_or(|(_, dims, _)| *dims != post_tiles);
                if need_alloc {
                    let mut device: Option<ID3D12Device> = None;
                    // SAFETY: the live list.
                    let device = unsafe { list.GetDevice(&mut device) }.ok().and(device)?;
                    let tex_desc = D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: post_tiles.0 as u64,
                        Height: post_tiles.1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: DXGI_FORMAT_R8_UINT,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                        ..Default::default()
                    };
                    let heap_props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                    let mut res: Option<ID3D12Resource> = None;
                    // SAFETY: local descriptors outlive call; created directly in SHADING_RATE_SOURCE.
                    unsafe {
                        device
                            .CreateCommittedResource(
                                &heap_props,
                                D3D12_HEAP_FLAG_NONE,
                                &tex_desc,
                                D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE,
                                None,
                                &mut res,
                            )
                            .ok()?;
                    }
                    let res = res?;
                    let uav_slot = SLOTS + pass.post_uav_next;
                    pass.post_uav_next = (pass.post_uav_next + 1) % POST_UAV_SLOTS;
                    // SAFETY: heap has SLOTS + POST_UAV_SLOTS descriptors.
                    let cpu = unsafe {
                        D3D12_CPU_DESCRIPTOR_HANDLE {
                            ptr: pass.heap.GetCPUDescriptorHandleForHeapStart().ptr + uav_slot * pass.stride as usize,
                        }
                    };
                    let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: DXGI_FORMAT_R8_UINT,
                        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                        ..Default::default()
                    };
                    // SAFETY: valid default-heap R8_UINT UAV texture and rotated descriptor slot.
                    unsafe { device.CreateUnorderedAccessView(&res, None, Some(&uav), cpu) };
                    pass.post_images[idx] = Some((res, post_tiles, uav_slot));
                }
                let (post_res, uav_slot) = pass.post_images[idx].as_ref().map(|(r, _, s)| (r.clone(), *s))?;
                if !cvr_gpu::command_resources::keep(list, &[post_res.as_raw()]) {
                    return None;
                }
                // SAFETY: valid live list, bound heap/root/pso, and retained resource.
                unsafe {
                    let post_gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
                        ptr: pass.heap.GetGPUDescriptorHandleForHeapStart().ptr + (uav_slot * pass.stride as usize) as u64,
                    };
                    list.ResourceBarrier(&[transition(
                        &post_res,
                        D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    )]);
                    list.SetComputeRoot32BitConstants(0, 48, &post_k as *const Constants as *const c_void, 0);
                    list.SetComputeRootDescriptorTable(1, post_gpu);
                    list.Dispatch(post_tiles.0.div_ceil(8), post_tiles.1.div_ceil(8), 1);
                    list.ResourceBarrier(&[transition(
                        &post_res,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_SHADING_RATE_SOURCE,
                    )]);
                }
                pass.post_next = (idx + 1) % POST_RING;
                Some((post_res, out_eye))
            })
        } else {
            None
        };
        let cloned = (valid_eye && lights_tracking()).then(|| image.clone());
        if valid_eye {
            LAST_RECORDED_EYE.store(pack_eye(eye), Relaxed);
            publish_foveated_image(image_raw as usize, eye);
        } else {
            disarm_skip();
            clear_foveated_image();
        }
        drop(guard);
        if valid_eye {
            if let Some(resource) = cloned {
                let mut g = LAST_IMAGE.lock().unwrap_or_else(|p| p.into_inner());
                *g = if WANTED.load(Acquire) {
                    Some(FoveatedImage { resource, eye })
                } else {
                    None
                };
            }
        } else {
            *LAST_IMAGE.lock().unwrap_or_else(|p| p.into_inner()) = None;
        }
        {
            let mut g = POST_IMAGE.lock().unwrap_or_else(|p| p.into_inner());
            *g = if WANTED.load(Acquire) {
                post_built.map(|(resource, eye)| FoveatedImage { resource, eye })
            } else {
                None
            };
        }
        count(0);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hidden_area::Fov;

    #[test]
    fn the_hidden_area_alone_keeps_no_rate_image() {
        // xr_vrs=0, no adaptive cutoff, no lights VRS, skip_compute=false: no image and no pass, whatever xr_hidden_area says
        assert!(!rate_image_used(0, 0.0, true, 0, false) && !rate_image_used(0, f32::NAN, true, 0, false) && !rate_image_used(0, -1.0, true, 0, false));
        assert!(!pass_wanted(0, 0.0, true, 0, false) && !pass_wanted(0, 0.0, false, 0, false));
        // skip_compute=true with hidden area on: keeps the rate image for lossless 1x1-visible / 4x4-hidden VRS
        // without paying ComputeShadingRateImage; with hidden area off, still drops the rate image.
        assert!(rate_image_used(0, 0.0, true, 0, true) && pass_wanted(0, 0.0, true, 0, true));
        assert!(!rate_image_used(0, 0.0, false, 0, true) && !pass_wanted(0, 0.0, false, 0, true));
        // fixed VRS: the image and the pass, hidden tiles included
        assert!(rate_image_used(1, 0.0, true, 0, false) && pass_wanted(1, 0.0, true, 0, false) && pass_wanted(2, 0.0, false, 0, false));
        // the adaptive cutoff computes the image anyway: the hidden tiles go into it, nothing else
        assert!(rate_image_used(0, 0.1, true, 0, false) && pass_wanted(0, 0.1, true, 0, false) && !pass_wanted(0, 0.1, false, 0, false));
        // lights VRS with hidden area on: keeps the rate image so RenderLightsIntegrate gets hidden/adaptive VRS;
        // without hidden area or fixed VRS, constants() would return None anyway so the image stays dropped.
        assert!(rate_image_used(0, 0.0, true, 1, false) && pass_wanted(0, 0.0, true, 1, false));
        assert!(!rate_image_used(0, 0.0, false, 1, false) && !pass_wanted(0, 0.0, false, 1, false));
    }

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

    /// RDNA 3 under engine stereo (8-pixel tiles, no additional rates, foveation mode 0 with the hidden area on; live
    /// only with the adaptive cutoff since pass_wanted): 2x2 on tiles wholly hidden in their own eye, mirrored between
    /// mirrored eyes, none over the seam.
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

    #[test]
    fn lights_vrs_params_matches_full_res_and_skips_half_res() {
        let eye = (1480, 1489);
        // Mode 0: off.
        assert_eq!(lights_vrs_params(0, 0, 0, 1480, 1489, eye), None);
        // Mode 1: 2x2 cap via MIN combiner on left eye, right eye, and full SBS.
        assert_eq!(lights_vrs_params(1, 0, 0, 1480, 1489, eye), Some((5, [0, 2])));
        assert_eq!(lights_vrs_params(1, 1480, 0, 1480, 1489, eye), Some((5, [0, 2])));
        assert_eq!(lights_vrs_params(1, 0, 0, 2960, 1489, eye), Some((5, [0, 2])));
        // Mode 2: full VRS image via OVERRIDE combiner.
        assert_eq!(lights_vrs_params(2, 0, 0, 1480, 1489, eye), Some((0, [0, 1])));
        // Half-res auxiliary draw (740px) or mismatched origin/height: skipped.
        assert_eq!(lights_vrs_params(1, 0, 0, 740, 744, eye), None);
        assert_eq!(lights_vrs_params(1, 740, 0, 740, 1489, eye), None);
        assert_eq!(lights_vrs_params(1, 100, 0, 1480, 1489, eye), None);
        assert_eq!(lights_vrs_params(1, 0, 16, 1480, 1489, eye), None);
    }

    #[test]
    fn skip_engine_compute_requires_all_safety_guards() {
        assert!(skip_engine_compute(true, true, true, true, true, 0.0, true));
        assert!(skip_engine_compute(true, true, true, true, true, -0.1, true));
        assert!(skip_engine_compute(true, true, true, true, true, f32::NAN, true));
        assert!(!skip_engine_compute(false, true, true, true, true, 0.0, true));
        assert!(!skip_engine_compute(true, false, true, true, true, 0.0, true));
        assert!(!skip_engine_compute(true, true, false, true, true, 0.0, true));
        assert!(!skip_engine_compute(true, true, true, false, true, 0.0, true));
        assert!(!skip_engine_compute(true, true, true, true, false, 0.0, true));
        assert!(!skip_engine_compute(true, true, true, true, true, 0.025, true));
        assert!(!skip_engine_compute(true, true, true, true, true, 0.0, false));
    }

    #[test]
    fn fallback_overwrite_writes_full_grid_1x1() {
        let k = fallback_overwrite_constants((136, 74), 16);
        assert_eq!(k.mode, [0, 1, 0, 1]);
        assert_eq!(k.grid, [136, 74, 16, 0]);
        assert_eq!(overwrite_rate(&k, 0, 0), Some(0));
        assert_eq!(overwrite_rate(&k, 67, 36), Some(0));
        assert_eq!(overwrite_rate(&k, 135, 73), Some(0));
        assert_eq!(overwrite_rate(&k, 136, 0), None);
    }

    #[test]
    fn skip_stage_ramps_up_and_drains_without_compute_prepare_desync() {
        let mut s = pack_skip_state(SkipStage::Off, 0);
        // Stay Off when ineligible.
        s = advance_skip_state(s, false);
        assert_eq!(unpack_skip_state(s), (SkipStage::Off, 0));
        assert!(!should_skip_compute(unpack_skip_state(s).0));
        assert_eq!(decide_prepare_skip(unpack_skip_state(s).0, true), PrepareSkipAction::RunEngine);

        // First eligible tick enters Arming: Prepare skips (overwrite), Compute still runs natively.
        s = advance_skip_state(s, true);
        assert_eq!(unpack_skip_state(s), (SkipStage::Arming, 0));
        assert!(!should_skip_compute(SkipStage::Arming));
        assert_eq!(decide_prepare_skip(SkipStage::Arming, true), PrepareSkipAction::SkipAndFoveate);

        // Disarming during Arming drops straight back to Off (Compute never skipped).
        assert_eq!(unpack_skip_state(disarm_skip_state(s)), (SkipStage::Off, 0));
        assert_eq!(unpack_skip_state(advance_skip_state(s, false)), (SkipStage::Off, 0));

        // Second eligible tick completes Arming -> FullSkip (SKIP_TRANSITION_TICKS == 2).
        s = advance_skip_state(s, true);
        assert_eq!(unpack_skip_state(s), (SkipStage::Arming, 1));
        assert!(!should_skip_compute(SkipStage::Arming));
        s = advance_skip_state(s, true);
        assert_eq!(unpack_skip_state(s), (SkipStage::FullSkip, 0));
        assert!(should_skip_compute(SkipStage::FullSkip));
        assert_eq!(decide_prepare_skip(SkipStage::FullSkip, true), PrepareSkipAction::SkipAndFoveate);

        // Any disable or async disarm from FullSkip enters Draining (Compute runs, Prepare skips + 1x1 overwrite).
        let drained = disarm_skip_state(s);
        assert_eq!(unpack_skip_state(drained), (SkipStage::Draining, 0));
        assert_eq!(unpack_skip_state(advance_skip_state(s, false)), (SkipStage::Draining, 0));
        assert!(!should_skip_compute(SkipStage::Draining));
        assert_eq!(decide_prepare_skip(SkipStage::Draining, true), PrepareSkipAction::SkipAndForce1x1);

        // Draining runs for SKIP_TRANSITION_TICKS ticks even if eligible flips true again or disarm fires mid-drain.
        s = advance_skip_state(drained, true);
        assert_eq!(unpack_skip_state(s), (SkipStage::Draining, 1));
        assert_eq!(unpack_skip_state(disarm_skip_state(s)), (SkipStage::Draining, 1));
        assert_eq!(decide_prepare_skip(SkipStage::Draining, true), PrepareSkipAction::SkipAndForce1x1);
        s = advance_skip_state(s, true);
        assert_eq!(unpack_skip_state(s), (SkipStage::Off, 0));

        // Unmarked or blocked command lists always fall back to RunEngine.
        for stage in [SkipStage::Off, SkipStage::Arming, SkipStage::FullSkip, SkipStage::Draining] {
            assert_eq!(decide_prepare_skip(stage, false), PrepareSkipAction::RunEngine);
        }
    }

    #[test]
    fn overwrite_rate_initializes_fovea_seam_ring_and_outer_tiles() {
        // Odd eye width (1081 px, 16 px tiles) puts tile tx=67 straddling the L/R eye seam [1072, 1088).
        let vrs = crate::vrs::Settings { mode: 2, width: 40.0, height: 40.0, offset_x: 0.0, offset_y: 0.0 };
        let mut k = constants((136, 74), 16, (1081, 1169), &vrs, true, [[0.5, 0.5]; 2], [None, None]).unwrap();
        k.mode[3] = 1;
        // Out of bounds -> None.
        assert_eq!(overwrite_rate(&k, 136, 0), None);
        assert_eq!(overwrite_rate(&k, 0, 74), None);
        // Seam tile -> Some(0) (explicit 1x1 write, never left uninitialized or coarsened).
        assert_eq!(tile_level(&k, 67, 36), None);
        assert_eq!(overwrite_rate(&k, 67, 36), Some(0));
        // Left & right eye foveal centres -> Some(0) (1x1).
        assert_eq!(overwrite_rate(&k, 33, 36), Some(0));
        assert_eq!(overwrite_rate(&k, 101, 36), Some(0));
        // Transition ring (left eye) -> Some(5) (2x2).
        let ring_tile = (0..67).find(|&tx| tile_level(&k, tx, 36) == Some(1)).expect("ring tile");
        assert_eq!(overwrite_rate(&k, ring_tile, 36), Some(5));
        // Far periphery corners (both eyes + right padding tile) -> Some(10) (4x4).
        assert_eq!(overwrite_rate(&k, 0, 0), Some(10));
        assert_eq!(overwrite_rate(&k, 135, 73), Some(10));
        // RDNA 3 (additional=false): outer tiles cap at 2x2 (5), never 4x4 (10).
        let mut k_rdna = constants((136, 74), 16, (1081, 1169), &vrs, false, [[0.5, 0.5]; 2], [None, None]).unwrap();
        k_rdna.mode[3] = 1;
        assert_eq!(overwrite_rate(&k_rdna, 0, 0), Some(5));
        // vrs.mode=0 with hidden area on: visible centre writes 0 (1x1), hidden corner writes 10 (4x4).
        let (fov, rendered) = quest3_left();
        let hidden = eye_hidden(&fov, &rendered, 90.0, 1081.0, 1169.0).unwrap();
        let vrs_off = crate::vrs::Settings { mode: 0, ..vrs };
        let mut k_hid = constants((136, 74), 16, (1081, 1169), &vrs_off, true, [[0.62, 0.41], [0.38, 0.41]], [Some(hidden), Some(hidden)]).unwrap();
        k_hid.mode[3] = 1;
        assert_eq!(overwrite_rate(&k_hid, 40, 30), Some(0));
        assert_eq!(overwrite_rate(&k_hid, 0, 0), Some(10));
    }

    #[test]
    fn screen_vrs_params_routes_each_pass_and_respects_mask_and_viewport() {
        let eye = (1532, 1540);
        let all = SCREEN_PASS_DEFAULT_MASK;
        // screen_vrs_active tracks lights_mode and pass-enable bits independently (bit 3 modifier alone is inactive).
        assert!(!screen_vrs_active(0, 0));
        assert!(!screen_vrs_active(0, SCREEN_PASS_RAIN_4X4));
        assert!(screen_vrs_active(1, 0));
        assert!(screen_vrs_active(0, SCREEN_PASS_RAIN));
        assert!(screen_vrs_active(0, all));
        // LightsIntegrate off disables RenderLightsIntegrate only; decoupled screen passes stay active.
        assert_eq!(screen_vrs_params(RENDER_LIGHTS_INTEGRATE_NODE, 0, all, 0, 0, 1532, 1540, eye), None);
        assert_eq!(screen_vrs_params(SCREEN_SPACE_RAIN_NODE, 0, all, 0, 0, 3064, 1540, eye), Some((1, 5, [0, 2])));
        assert_eq!(screen_vrs_params(RENDER_SHADOWMASK_NODE, 0, all, 0, 0, 1532, 1540, eye), Some((2, 5, [0, 2])));
        assert_eq!(screen_vrs_params(SCREEN_SPACE_HEAT_HAZE_NODE, 0, all, 0, 0, 1532, 1540, eye), Some((3, 5, [0, 2])));
        // LightsIntegrate mode 1 vs mode 2.
        assert_eq!(screen_vrs_params(RENDER_LIGHTS_INTEGRATE_NODE, 1, all, 0, 0, 1532, 1540, eye), Some((0, 5, [0, 2])));
        assert_eq!(screen_vrs_params(RENDER_LIGHTS_INTEGRATE_NODE, 2, all, 1532, 0, 1532, 1540, eye), Some((0, 0, [0, 1])));
        // ScreenSpaceRain SBS: 2x2 MIN by default (even if lights_mode == 2), 4x4 OVERRIDE only with SCREEN_PASS_RAIN_4X4.
        assert_eq!(screen_vrs_params(SCREEN_SPACE_RAIN_NODE, 1, all, 0, 0, 3064, 1540, eye), Some((1, 5, [0, 2])));
        assert_eq!(screen_vrs_params(SCREEN_SPACE_RAIN_NODE, 2, all, 0, 0, 3064, 1540, eye), Some((1, 5, [0, 2])));
        assert_eq!(
            screen_vrs_params(SCREEN_SPACE_RAIN_NODE, 1, all | SCREEN_PASS_RAIN_4X4, 0, 0, 3064, 1540, eye),
            Some((1, 0, [0, 1]))
        );
        // RenderShadowmask: 2x2 MIN on both per-eye and SBS full-res draws (even if lights_mode == 2).
        assert_eq!(screen_vrs_params(RENDER_SHADOWMASK_NODE, 1, all, 0, 0, 1532, 1540, eye), Some((2, 5, [0, 2])));
        assert_eq!(screen_vrs_params(RENDER_SHADOWMASK_NODE, 2, all, 0, 0, 3064, 1540, eye), Some((2, 5, [0, 2])));
        // ScreenSpaceHeatHaze: 2x2 MIN on left eye and right eye (even if lights_mode == 2).
        assert_eq!(screen_vrs_params(SCREEN_SPACE_HEAT_HAZE_NODE, 1, all, 0, 0, 1532, 1540, eye), Some((3, 5, [0, 2])));
        assert_eq!(screen_vrs_params(SCREEN_SPACE_HEAT_HAZE_NODE, 2, all, 1532, 0, 1532, 1540, eye), Some((3, 5, [0, 2])));
        // Mask bits gate each screen pass individually without affecting LightsIntegrate.
        assert_eq!(screen_vrs_params(SCREEN_SPACE_RAIN_NODE, 1, all & !SCREEN_PASS_RAIN, 0, 0, 3064, 1540, eye), None);
        assert_eq!(screen_vrs_params(RENDER_SHADOWMASK_NODE, 1, 0, 0, 0, 1532, 1540, eye), None);
        assert_eq!(screen_vrs_params(RENDER_LIGHTS_INTEGRATE_NODE, 1, 0, 0, 0, 1532, 1540, eye), Some((0, 5, [0, 2])));
        // Half-res auxiliary draws, zero eye size, and unknown nodes (including RenderFogOverlay) are skipped.
        assert_eq!(screen_vrs_params(SCREEN_SPACE_RAIN_NODE, 1, all, 0, 0, 1532, 770, eye), None);
        assert_eq!(screen_vrs_params(SCREEN_SPACE_RAIN_NODE, 1, all, 0, 0, 3064, 1540, (0, 0)), None);
        assert_eq!(screen_vrs_params(0x357_4CC0, 1, all, 0, 0, 1532, 1540, eye), None);
        assert_eq!(screen_vrs_params(0x1234_5678, 1, all, 0, 0, 1532, 1540, eye), None);
    }

    #[test]
    fn bloom_tonemap_vrs_params_match_output_eye_and_gate_on_mask() {
        let out_eye = (3064, 3080);
        // Bit 4 activates screen_vrs_active; modifier bit 5 alone must NOT activate it.
        assert!(!screen_vrs_active(0, 0));
        assert!(!screen_vrs_active(0, SCREEN_PASS_BLOOM_TONEMAP_4X4));
        assert!(screen_vrs_active(0, SCREEN_PASS_BLOOM_TONEMAP));
        // Off without bit 4; enabled at 2x2 MIN in default mask (0x17).
        let pre_only = SCREEN_PASS_RAIN | SCREEN_PASS_SHADOWMASK | SCREEN_PASS_HEAT_HAZE;
        assert_eq!(bloom_vrs_params(pre_only, 0, 0, 6128, 3080, out_eye), None);
        assert_eq!(bloom_vrs_params(SCREEN_PASS_DEFAULT_MASK, 0, 0, 6128, 3080, out_eye), Some((5, [0, 2])));
        assert_eq!(bloom_vrs_params(SCREEN_PASS_BLOOM_TONEMAP_4X4, 0, 0, 6128, 3080, out_eye), None);
        // 2x2 MIN on SBS and single-eye full-output viewports.
        assert_eq!(bloom_vrs_params(SCREEN_PASS_BLOOM_TONEMAP, 0, 0, 6128, 3080, out_eye), Some((5, [0, 2])));
        assert_eq!(bloom_vrs_params(SCREEN_PASS_BLOOM_TONEMAP, 0, 0, 3064, 3080, out_eye), Some((5, [0, 2])));
        assert_eq!(bloom_vrs_params(SCREEN_PASS_BLOOM_TONEMAP, 3064, 0, 3064, 3080, out_eye), Some((5, [0, 2])));
        // 4x4 OVERRIDE with bit 5.
        let m4 = SCREEN_PASS_BLOOM_TONEMAP | SCREEN_PASS_BLOOM_TONEMAP_4X4;
        assert_eq!(bloom_vrs_params(m4, 0, 0, 6128, 3080, out_eye), Some((0, [0, 1])));
        // Half-res bloom mip and pre-DLSS render-res viewports are skipped.
        assert_eq!(bloom_vrs_params(m4, 0, 0, 3064, 1540, out_eye), None);
        assert_eq!(bloom_vrs_params(m4, 0, 0, 1532, 1540, out_eye), None);
        assert_eq!(bloom_vrs_params(m4, 0, 0, 6128, 3080, (0, 0)), None);
        // Padded half-res bloom mip 0 (3072x1664) must NOT corrupt OBSERVED_POST_EYE under DLSS Perf.
        assert_eq!(observe_post_eye_candidate(0, 0, 3072, 1664, (1532, 1540), (3064, 3080)), None);
        assert_eq!(observe_post_eye_candidate(0, 0, 6128, 3080, (1532, 1540), (3064, 3080)), Some((3064, 3080)));
    }

    #[test]
    fn viewport_matches_pre_dlss_and_guards_post_dlss_mirror() {
        let eye = (1532, 1540);
        let fov_img = 0x2301_33BB_BB0usize;
        let mirror_img = 0x2320_3068_690usize;
        let override_c = [0, 1];
        let mismatch = |img, fimg, c, vps: &[[f32; 4]], e| {
            first_mismatched_foveated_viewport(img, fimg, c, vps, e, e)
        };

        // Valid pre-DLSS left, right, SBS, and 2-viewport stereo: must NOT guard.
        assert!(viewport_matches_foveated_eye(0, 0, 1532, 1540, eye));
        assert!(viewport_matches_foveated_eye(1532, 0, 1532, 1540, eye));
        assert!(viewport_matches_foveated_eye(0, 0, 3064, 1540, eye));
        assert_eq!(mismatch(fov_img, fov_img, override_c, &[[0.0, 0.0, 1532.0, 1540.0]], eye), None);
        assert_eq!(
            mismatch(
                fov_img,
                fov_img,
                override_c,
                &[[0.0, 0.0, 1532.0, 1540.0], [1532.0, 0.0, 1532.0, 1540.0]],
                eye
            ),
            None
        );

        // Exact tolerance boundary: <= 2.5 px matches; > 2.5 px mismatches on every axis.
        assert!(viewport_matches_foveated_eye_f32([2.5, 2.5, 1534.5, 1542.5], eye));
        assert!(viewport_matches_foveated_eye_f32([1534.5, 0.0, 1529.5, 1537.5], eye));
        assert!(viewport_matches_foveated_eye_f32([0.0, 0.0, 3066.5, 1540.0], eye));
        assert!(!viewport_matches_foveated_eye_f32([2.6, 0.0, 1532.0, 1540.0], eye));
        assert!(!viewport_matches_foveated_eye_f32([0.0, 2.6, 1532.0, 1540.0], eye));
        assert!(!viewport_matches_foveated_eye_f32([0.0, 0.0, 1535.0, 1540.0], eye));
        assert!(!viewport_matches_foveated_eye_f32([0.0, 0.0, 1532.0, 1543.0], eye));
        assert!(!viewport_matches_foveated_eye_f32([0.0, 0.0, 3067.0, 1540.0], eye));

        // Post-DLSS full-res mirror composite passes (single-eye, right-eye, SBS, 2-viewport): MUST guard.
        let full_l = [0.0, 0.0, 3064.0, 3080.0];
        let full_r = [3064.0, 0.0, 3064.0, 3080.0];
        let full_sbs = [0.0, 0.0, 6128.0, 3080.0];
        assert_eq!(mismatch(fov_img, fov_img, override_c, &[full_l], eye), Some(full_l));
        assert_eq!(mismatch(fov_img, fov_img, override_c, &[full_r], eye), Some(full_r));
        assert_eq!(mismatch(fov_img, fov_img, override_c, &[full_sbs], eye), Some(full_sbs));
        assert_eq!(mismatch(fov_img, fov_img, override_c, &[full_l, full_r], eye), Some(full_l));

        // 2-viewport partial mismatch reports the mismatching second viewport (`vp[1]`), not `vp[0]`.
        let valid_l = [0.0, 0.0, 1532.0, 1540.0];
        let bad_r = [1600.0, 0.0, 1532.0, 1540.0];
        assert_eq!(mismatch(fov_img, fov_img, override_c, &[valid_l, bad_r], eye), Some(bad_r));

        // 3+ viewport binds (SV_ViewportArrayIndex) and negative/non-finite active viewports fail closed.
        let neg_vp = [-16.0, 0.0, 1532.0, 1540.0];
        let third_bad = [0.0, 0.0, 766.0, 770.0];
        assert_eq!(
            mismatch(fov_img, fov_img, override_c, &[valid_l, [1532.0, 0.0, 1532.0, 1540.0], third_bad], eye),
            Some(third_bad)
        );
        assert_eq!(mismatch(fov_img, fov_img, override_c, &[neg_vp], eye), Some(neg_vp));
        assert!(mismatch(fov_img, fov_img, override_c, &[[f32::NAN, 0.0, 1532.0, 1540.0]], eye).is_some());
        assert!(mismatch(fov_img, fov_img, override_c, &[[0.0, 0.0, 20000.0, 1540.0]], eye).is_some());

        // Unused zero-area secondary slots are skipped, while an active mismatched primary slot still guards.
        let zero_vp = [0.0, 0.0, 0.0, 0.0];
        assert_eq!(mismatch(fov_img, fov_img, override_c, &[valid_l, zero_vp], eye), None);
        assert_eq!(mismatch(fov_img, fov_img, override_c, &[full_l, zero_vp], eye), Some(full_l));

        // DRS fallback eye accepts in-flight pre-DLSS draws at the new DRS step while still guarding mirrors.
        let drs_eye = (1600, 1608);
        let drs_vp = [0.0, 0.0, 1600.0, 1608.0];
        assert_eq!(
            first_mismatched_foveated_viewport(fov_img, fov_img, override_c, &[drs_vp], eye, drs_eye),
            None
        );
        assert_eq!(
            first_mismatched_foveated_viewport(fov_img, fov_img, override_c, &[full_l], eye, drs_eye),
            Some(full_l)
        );

        // Smaller offscreen / planar-reflection / half-res targets binding the foveated image: MUST guard.
        assert_eq!(mismatch(fov_img, fov_img, override_c, &[[0.0, 0.0, 766.0, 770.0]], eye), Some([0.0, 0.0, 766.0, 770.0]));
        assert_eq!(mismatch(fov_img, fov_img, override_c, &[[0.0, 0.0, 1696.0, 1360.0]], eye), Some([0.0, 0.0, 1696.0, 1360.0]));
        assert_eq!(mismatch(fov_img, fov_img, override_c, &[[0.0, 0.0, 456.0, 456.0]], eye), Some([0.0, 0.0, 456.0, 456.0]));

        // Non-OVERRIDE image combiners (MIN=2, MAX=3, SUM=4) on mismatched viewports: MUST guard.
        for c1 in [1, 2, 3, 4] {
            assert_eq!(mismatch(fov_img, fov_img, [0, c1], &[full_l], eye), Some(full_l));
        }

        // Native 1.0x render scale: full-res viewports align with the native foveated image -> no guard.
        let native_eye = (3064, 3080);
        assert_eq!(mismatch(fov_img, fov_img, override_c, &[full_l], native_eye), None);
        assert_eq!(mismatch(fov_img, fov_img, override_c, &[full_r], native_eye), None);
        assert_eq!(mismatch(fov_img, fov_img, override_c, &[full_sbs], native_eye), None);

        // Non-matching image, PASSTHROUGH combiner, unknown eye, or empty viewport slice: never guard.
        assert_eq!(mismatch(mirror_img, fov_img, override_c, &[[0.0, 0.0, 1696.0, 1360.0]], eye), None);
        assert_eq!(mismatch(0, fov_img, override_c, &[full_l], eye), None);
        assert_eq!(mismatch(fov_img, 0, override_c, &[full_l], eye), None);
        assert_eq!(mismatch(fov_img, fov_img, [0, 0], &[full_l], eye), None);
        assert_eq!(mismatch(fov_img, fov_img, override_c, &[full_l], (0, 0)), None);
        assert_eq!(mismatch(fov_img, fov_img, override_c, &[], eye), None);
    }

    #[test]
    fn sanitized_vrs_preserves_d3d12_combiner_semantics() {
        // PASSTHROUGH (0): unchanged.
        assert_eq!(sanitized_vrs_state(5, [1, 0]), (5, [1, 0]));
        // OVERRIDE (1) and MIN (2) with non-1x1 base rate: replacing image with 1x1 yields 1x1 everywhere.
        assert_eq!(sanitized_vrs_state(5, [0, 1]), (0, [0, 0]));
        assert_eq!(sanitized_vrs_state(5, [3, 1]), (0, [0, 0]));
        assert_eq!(sanitized_vrs_state(5, [0, 2]), (0, [0, 0]));
        assert_eq!(sanitized_vrs_state(10, [4, 2]), (0, [0, 0]));
        // MAX (3) and SUM (4): replacing image with 1x1 preserves base rate and combiners[0].
        assert_eq!(sanitized_vrs_state(5, [0, 3]), (5, [0, 0]));
        assert_eq!(sanitized_vrs_state(5, [3, 3]), (5, [3, 0]));
        assert_eq!(sanitized_vrs_state(5, [1, 4]), (5, [1, 0]));
        // Unknown combiner value: safe 1x1 fallback.
        assert_eq!(sanitized_vrs_state(5, [2, 99]), (0, [0, 0]));
    }
}
