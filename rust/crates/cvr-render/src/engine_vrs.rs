//! The engine's own adaptive shading rate under the port: its luminance cutoff.
//!
//! ComputeShadingRateImage (0x33E8DE0) builds the rate image every G-buffer draw is shaded with (OVERRIDE combiner,
//! rate_foveation.rs) from the luminance variance of each 16-pixel tile, coarsening a tile (up to 2x2) whose variance
//! stays below Rendering/VariableRateShading/VarianceCutoff -- 0.025 by default, a desktop tuning. Read every frame by
//! that node (with MotionFactor and ScreenEdgeFactor). In VR, at 1081x1169 per eye on the night street of AutoSave-4,
//! 96.5 % of the tiles stayed at 1x1; at 0.1 the engine coarsened 44 % of them (RenderElements 3.59 -> 3.23 ms), at
//! 0.3 78 % (2.93 ms; vr_bench gpu-vrscut-*, 2026-11-28). The tiles it coarsens are the ones whose luminance barely
//! changes, wherever they are -- content-adaptive, unlike the foveation's fixed periphery, and the two combine (each
//! axis the coarser of the two).
//!
//! `xr_vrs_adaptive_cutoff` (vrport.ini): the cutoff the engine uses while the port runs. OFF by default (a missing key,
//! 0 or less: the cutoff written as 0, under which no tile's variance falls, so every tile stays at 1x1 -- the user's
//! call, 2026-11-29: no variable-rate shading in VR); a value above 0 is the cutoff. Same-launch, each against a reference taken right after it with the engine's 0.025 (vr_bench
//! gpu-vrs-adaptive): 0.05 / 0.1 / 0.2 / 0.3 coarsened 15 / 44 / 65 / 77 % of the tiles, RenderElements -0.35 (0.1) /
//! -0.52 (0.2) / -0.58 ms (0.3), 52.2 -> 53.3 / 53.8 / 53.8 fps, luma PSNR 33.6 / 34.3 / 31.5 dB and sharpness 0.996 /
//! 1.015 / 1.006 against the reference -- the two captures of one mode differ by ~34 dB / 1.00.
//! Written into the ConfigVar<float> (value at +0x30), after its name and category are checked.
use core::ffi::c_char;
use std::sync::atomic::{AtomicU32, Ordering};

use cvr_engine::code;

/// Rendering/VariableRateShading/VarianceCutoff: a ConfigVar<float> in .data (game 2.5, sub_1401608F0 builds it).
const VARIANCE_CUTOFF_RVA: usize = 0x4D3_5A50;
const NAME: &[u8] = b"VarianceCutoff\0";
const CATEGORY: &[u8] = b"Rendering/VariableRateShading\0";
const VALUE: usize = 0x30;

/// The cutoff a missing key means: off.
pub const DEFAULT_CUTOFF: f32 = 0.0;
/// The setting (f32 bits; 0 off; DEFAULT_CUTOFF until the ini is read).
static WANTED: AtomicU32 = AtomicU32::new(0);
/// What was written last (f32 bits), so an unchanged value costs one compare a frame.
static WRITTEN: AtomicU32 = AtomicU32::new(u32::MAX);

/// The cutoff a setting asks for: 0 (off) or a value within the var's range [0, 1].
pub fn sanitize(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 { value.min(1.0) } else { 0.0 }
}

/// `xr_vrs_adaptive_cutoff=<f>` from the ini's text (the poller calls this when the file changed).
pub fn read_ini(path: *const c_char) {
    if path.is_null() {
        return;
    }
    // SAFETY: the poller's NUL-terminated path.
    let path = unsafe { core::ffi::CStr::from_ptr(path) }.to_string_lossy().into_owned();
    let Ok(text) = std::fs::read(&path) else { return };
    WANTED.store(parse(&String::from_utf8_lossy(&text)).to_bits(), Ordering::Relaxed);
}
fn parse(text: &str) -> f32 {
    let mut value = DEFAULT_CUTOFF;
    for line in text.lines() {
        let Some((key, rest)) = line.split_once('=') else { continue };
        if key.trim() == "xr_vrs_adaptive_cutoff" {
            value = rest.trim().parse::<f32>().map_or(0.0, sanitize);
        }
    }
    value
}

/// The setting now in force (0: off).
pub fn cutoff() -> f32 {
    f32::from_bits(WANTED.load(Ordering::Relaxed))
}

fn c_string_is(address: usize, expected: &[u8]) -> bool {
    let mut bytes = [0u8; 32];
    code::read::<usize>(address).is_some_and(|p| code::read_bytes(p, &mut bytes[..expected.len()]) && &bytes[..expected.len()] == expected)
}
/// The var, when it is the one this build knows (its name and category pointers name it).
fn var() -> Option<usize> {
    let at = code::rva(VARIANCE_CUTOFF_RVA);
    (c_string_is(at + 8, NAME) && c_string_is(at + 16, CATEGORY)).then_some(at)
}

/// Tick: once a frame (the present thread): the setting written into the engine's var when it changed.
pub fn tick() {
    let wanted = WANTED.load(Ordering::Relaxed);
    if wanted == WRITTEN.load(Ordering::Relaxed) {
        return;
    }
    WRITTEN.store(wanted, Ordering::Relaxed);
    let Some(at) = var() else {
        cvr_host::log!("[engine-vrs] Rendering/VariableRateShading/VarianceCutoff not found at its 2.5 address: left as it is\n");
        return;
    };
    // 0: no tile's variance falls under it, every tile shaded at the full rate
    let value = f32::from_bits(wanted).max(0.0);
    let before = code::read::<f32>(at + VALUE).unwrap_or(f32::NAN);
    if code::write::<f32>(at + VALUE, value) {
        cvr_host::log!("[engine-vrs] VarianceCutoff {:.3} -> {:.3} (xr_vrs_adaptive_cutoff {:.3})\n", before, value, f32::from_bits(wanted));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_parses_within_the_vars_range() {
        assert_eq!(parse("xr_vrs=2\nxr_vrs_adaptive_cutoff=0.1\n"), 0.1);
        assert_eq!(parse("xr_vrs_adaptive_cutoff = 3\r\n"), 1.0);
        assert_eq!(parse("xr_vrs_adaptive_cutoff=-1\n"), 0.0);
        assert_eq!(parse("xr_vrs_adaptive_cutoff=abc\n"), 0.0);
        assert_eq!(parse("xr_sharpmix=0.5\n"), DEFAULT_CUTOFF);
        assert_eq!(parse("xr_vrs_adaptive_cutoff=0\n"), 0.0);
        assert_eq!(f32::from_bits(WANTED.load(Ordering::Relaxed)), DEFAULT_CUTOFF);
    }
}
