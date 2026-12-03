//! The binocular gaze centre, owned here (formerly include/Camera/GazeCenter.hpp's inline atomics): one gaze ray through
//! the vertical centre of the rendered views -- its tangent and its NDC height -- published by the frame loop from the
//! asymmetric windows each cycle the views carry stats, and whether the head looks along it (the HUD natives switch it
//! off in menus, for the device camera and the head-aimed weapon). The header's atomics are references to these; its
//! Read, CanvasOffset and the C++ shims read them there.
//!
//! While the HUD panel is on, the published centre is head-forward (zero): on a headset whose vertical FOV is asymmetric (Quest 3: tan
//! up 0.97, down -1.43) the windows' middle is ~13 degrees below where the eyes look, and the scanner reticle, the
//! persistent dot and the targeting ray all followed it there (2026-12-03 report: the scanner opens "looking down").
//! `CyberpunkVR_GazeOnDisplayCentre=1` restores the display's vertical middle.
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};

/// 1: the gaze centre is the windows' vertical middle (the pre-2026-12-03 behaviour); 0 (default): head-forward.
#[no_mangle]
pub static CyberpunkVR_GazeOnDisplayCentre: AtomicI32 = AtomicI32::new(0);

#[repr(C)]
pub struct GazeShared {
    /// cvr::gaze::Center {tangentY, ndcY} as its bits (the tangent in the low half).
    pub center_bits: AtomicU64,
    pub head_look: AtomicBool,
}
const _: () = assert!(core::mem::size_of::<GazeShared>() == 16, "mirrored by include/Camera/GazeCenter.hpp");

pub static GAZE: GazeShared = GazeShared { center_bits: AtomicU64::new(0), head_look: AtomicBool::new(true) };
#[no_mangle]
pub extern "C" fn cvr_xr_gaze_shared() -> *const GazeShared {
    &GAZE
}

/// The centre's bits as std::bit_cast of {tangentY, ndcY} gives them.
pub fn center_bits(tangent_y: f32, ndc_y: f32) -> u64 {
    u64::from(tangent_y.to_bits()) | (u64::from(ndc_y.to_bits()) << 32)
}
/// cvr::gaze::Publish.
pub fn publish(tangent_y: f32, ndc_y: f32) {
    GAZE.center_bits.store(center_bits(tangent_y, ndc_y), Ordering::Release);
}
/// The centre a cycle publishes from its windows' centre ({tangentY, ndcY}): head-forward unless opted into the
/// display's vertical middle.
pub fn published_centre(windows: [f32; 2], on_display_centre: bool) -> [f32; 2] {
    if on_display_centre {
        windows
    } else {
        [0.0; 2]
    }
}
/// Whether the gaze centre stays on the display's vertical middle: when opted in, or when the HUD panel is off. Without
/// the panel the game's own 2D HUD (the scanner reticle with it) is drawn into each eye about the window's middle, and
/// the targeting ray must stay re-aimed there to agree with it.
pub fn on_display_centre(opted_in: bool, hud_panel_on: bool) -> bool {
    opted_in || !hud_panel_on
}
/// The frame loop's publish: the windows' centre, head-forward while the HUD panel places the scanner.
pub fn publish_from_windows(windows: [f32; 2], hud_panel_on: bool) {
    let opted_in = CyberpunkVR_GazeOnDisplayCentre.load(Ordering::Relaxed) != 0;
    let c = published_centre(windows, on_display_centre(opted_in, hud_panel_on));
    publish(c[0], c[1]);
}
/// cvr::gaze::Read: the centre while the head looks along it, else none.
pub fn read() -> (f32, f32) {
    if !GAZE.head_look.load(Ordering::Relaxed) {
        return (0.0, 0.0);
    }
    let bits = GAZE.center_bits.load(Ordering::Acquire);
    (f32::from_bits(bits as u32), f32::from_bits((bits >> 32) as u32))
}

#[cfg(test)]
mod tests {
    //! The bits' order, the published centre read back, and none while the head does not look.
    use super::*;

    #[test]
    fn published_and_read() {
        assert_eq!(center_bits(1.0, 0.0), 0x3F80_0000);
        assert_eq!(center_bits(0.0, -2.0), 0xC000_0000_0000_0000);
        assert!(GAZE.head_look.load(Ordering::Relaxed));
        publish(-0.2, -0.25);
        assert_eq!(read(), (-0.2, -0.25));
        GAZE.head_look.store(false, Ordering::Relaxed);
        assert_eq!(read(), (0.0, 0.0));
        GAZE.head_look.store(true, Ordering::Relaxed);
        publish(0.0, 0.0);
    }

    #[test]
    fn head_forward_unless_opted_into_the_display_centre() {
        // the Quest 3 windows' middle: tan up 0.9669, down -1.4293 -> -0.2312 (~13 degrees below head-forward)
        let windows = [-0.2312, -0.1934];
        assert_eq!(CyberpunkVR_GazeOnDisplayCentre.load(Ordering::Relaxed), 0, "head-forward is the default");
        assert_eq!(published_centre(windows, false), [0.0, 0.0]);
        assert_eq!(published_centre(windows, true), windows);
        assert_eq!(published_centre([0.0, 0.0], true), [0.0, 0.0]);
        // head-forward only while the panel places the scanner; without it the game's HUD sits on the window middle
        assert!(!on_display_centre(false, true));
        assert!(on_display_centre(false, false));
        assert!(on_display_centre(true, true));
    }
}
