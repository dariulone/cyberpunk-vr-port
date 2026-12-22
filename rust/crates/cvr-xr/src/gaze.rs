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

/// 0 (default) or 1: unified angular-midpoint vertical FOV centre; -1: force optical axis (0 deg).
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
/// Whether the gaze centre uses the unified angular vertical centre: always by default (whether the 3D HUD panel
/// is on or off), unless explicitly forced to the optical axis (`CyberpunkVR_GazeOnDisplayCentre < 0`).
pub fn on_display_centre(mode: i32, hud_panel_on: bool) -> bool {
    mode >= 0 || !hud_panel_on
}
/// The frame loop's publish: the unified angular-midpoint vertical centre for scanner, interaction, looting & gaze.
pub fn publish_from_windows(windows: [f32; 2], hud_panel_on: bool) {
    let mode = CyberpunkVR_GazeOnDisplayCentre.load(Ordering::Relaxed);
    let c = published_centre(windows, on_display_centre(mode, hud_panel_on));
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
    fn angular_midpoint_is_default_centre() {
        // Quest 3 (+44 deg / -55 deg): midpoint between angular centre (-5.5 deg) and rectilinear middle (-13.0 deg)
        // is ~-9.3 deg (tan ~-0.1638, 47.2% from top).
        let up = 44.0f32.to_radians().tan();
        let down = (-55.0f32).to_radians().tan();
        let windows = crate::views::gaze_from_windows(up, down, up, down);
        let middle_tan = (up + down) * 0.5;
        let half_tan = (up - down) * 0.5;
        let expected_tan = 0.5 * ((-5.5f32).to_radians().tan() + middle_tan);
        let expected_ndc = expected_tan / half_tan;
        assert!((windows[0] - expected_tan).abs() < 1e-5);
        assert!((windows[1] - expected_ndc).abs() < 1e-5);
        let deg = windows[0].atan().to_degrees();
        assert!(deg > -9.5 && deg < -9.1, "expected ~-9.3 deg on Quest 3, got {deg}");
        // Verify 0.000 px agreement between 3D ray/panel projection and shifted 2D HUD dot (`shift_ink_camera`
        // moves the unshifted canvas centre from H/2 to `(1 + middle_tan/half_tan) * H/2`, then CanvasOffset
        // adds `-windows[1] * H/2`):
        let h = 3088.0f32;
        let y_ray = (1.0 - (windows[0] - middle_tan) / half_tan) * (h * 0.5);
        let y_dot = (1.0 + middle_tan / half_tan) * (h * 0.5) - windows[1] * (h * 0.5);
        assert!((y_ray - y_dot).abs() < 1e-3, "y_ray={y_ray} y_dot={y_dot}");
        assert!((y_ray / h - 0.472).abs() < 0.005, "expected ~47.2% from top, got {}", y_ray / h);
        assert_eq!(CyberpunkVR_GazeOnDisplayCentre.load(Ordering::Relaxed), 0);
        assert!(on_display_centre(0, true));
        assert!(on_display_centre(0, false));
        assert!(!on_display_centre(-1, true));
        assert!(on_display_centre(-1, false));
        assert_eq!(published_centre(windows, true), windows);
        assert_eq!(published_centre(windows, false), [0.0, 0.0]);
    }
}
