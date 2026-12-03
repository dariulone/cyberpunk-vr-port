//! WHICH GPUS GET SINGLE PASS' VIEW-INSTANCED TWINS (single_pass_pipelines.rs asks once, from the device that creates the
//! first material root).
//!
//! On an AMD Radeon (RX 7900 XTX, 2026-12) the view-instanced twin draw renders the left eye wrong: whole material
//! triangles of the left eye (its viewport at x = 0 and its camera were not told apart) come out pitch black and
//! flicker frame to frame, while the right eye is right. Measured live (build/radeon-black-bisect-report.md):
//! - Not the view index. With the eyes swapped between the views (view 0 the right eye, view 1 the left), the black stays
//!   in the left eye.
//! - Not the eyes' state. Engine single pass draws the left record's own state for both views, and the same record drawn
//!   once per eye with the engine's pipeline is clean.
//! - Only the twin draw: with no twin, both single pass paths send each eye's draw on its own (broadcast: twice; the
//!   pair path: the kept left draw before its partner), and the image is clean.
//!
//! These twins never ran on a Radeon before the engine's pipeline library was refused: the library's pipelines never
//! reached the creation hooks, so no material pipeline was registered. Turning them off there keeps what the Radeon
//! had, and engine single pass keeps its one recording for both eyes. NVIDIA, where the twins were developed, keeps
//! them. `CVR_SINGLE_PASS_TWINS=1` turns them back on anywhere, to try a later driver.

/// PCI vendor id of AMD / ATI.
pub const VENDOR_AMD: u32 = 0x1002;

/// Whether a GPU of `vendor_id` draws with view-instanced twins (`forced`: the environment asked for them anyway).
pub fn view_instanced_twins_allowed(vendor_id: u32, forced: bool) -> bool {
    forced || vendor_id != VENDOR_AMD
}

/// The environment's override, read once by the caller: `CVR_SINGLE_PASS_TWINS=1`.
pub fn forced_by_environment() -> bool {
    std::env::var("CVR_SINGLE_PASS_TWINS").is_ok_and(|v| v.trim() == "1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radeon_draws_each_eye_on_its_own_unless_forced() {
        assert!(!view_instanced_twins_allowed(VENDOR_AMD, false));
        assert!(view_instanced_twins_allowed(VENDOR_AMD, true));
    }

    #[test]
    fn other_vendors_keep_the_twins() {
        assert!(view_instanced_twins_allowed(0x10DE, false));
        assert!(view_instanced_twins_allowed(0x8086, false));
        // An unknown adapter (no id read) keeps the twins, as before.
        assert!(view_instanced_twins_allowed(0, false));
    }
}
