//! The port's settings (stage 3, docs/rust-migration-plan.md): vrport.ini read line by line into the variables
//! src/Core/LiveControlsPoll.cpp applies. The file is read through the C runtime -- text mode, `fgets`, `sscanf_s` --
//! so a line means exactly what it meant to the C++ loop, quirks included (a key read as `%d` stops at its first
//! non-digit, a 200-byte line is two lines, Ctrl-Z ends the file).
pub use cvr_crt as crt;
pub mod fbt_settings;
pub mod fbt_font;
pub mod fbt_calibration_file;
pub mod first_launch;
pub mod game_settings;
pub mod hud_layout;
pub mod json;
pub mod desktop_window;
pub mod launch_override;
pub mod launcher;
pub mod launcher_dialog;
pub mod launcher_presets;
pub mod xml_merge;
pub mod yaml;
pub mod archive_manifest;
pub mod live_controls;
pub mod live_controls_block;
pub mod live_controls_ui_state;
pub mod settings_profile;
pub mod haptic_route;
pub mod wheel_range;
pub mod streaming_placement;
pub mod updater;
pub mod map_resolution;
pub mod hud_resolution;

use core::ffi::{c_char, c_void};
use core::sync::atomic::{AtomicBool, AtomicI32, Ordering};
pub use live_controls::LiveControlsValues;

/// `xr_vcache_affinity` as the plugin's Load read it from vrport.ini (1 when the key or the file is missing; 0 turns
/// the 3D V-Cache pin off, cvr-ffi's vcache_affinity.rs). Not a live control -- the pin is made once, at Load -- but
/// vrport.ini is rewritten whole by the overlay's save (cvr-render live_controls_ui.rs), where a key left out is a key
/// deleted: the save writes this value back so a player's `xr_vcache_affinity=0` survives the next overlay change.
pub static VCACHE_AFFINITY: AtomicI32 = AtomicI32::new(1);

static STREAMING_CLEANUP: AtomicBool = AtomicBool::new(false);

pub fn streaming_cleanup_enabled() -> bool {
    STREAMING_CLEANUP.load(Ordering::Acquire)
}

pub fn set_streaming_cleanup(enabled: bool) {
    STREAMING_CLEANUP.store(enabled, Ordering::Release);
}

fn parse_streaming_cleanup(line: &[u8]) -> Option<bool> {
    let line = std::str::from_utf8(line).ok()?.trim_start_matches('\u{feff}');
    let (key, value) = line.split_once('=')?;
    (key.trim() == "xr_streaming_cleanup_on_menu").then(|| value.split([';', '#']).next().unwrap_or("").trim() == "1")
}

/// The ini at `path` (the plugin's ANSI path) parsed into `v`, the subsystems' keys into `s` through their own C++
/// parsers; false when the file cannot be opened, and then nothing is changed.
///
/// # Safety
/// `path` is a NUL-terminated string, `v` a LiveControlsValues and `s` the LiveControlsSubsystems of
/// include/Core/LiveControlsParse.hpp.
#[no_mangle]
pub unsafe extern "C" fn cvr_settings_parse_live_controls(path: *const c_char, v: *mut LiveControlsValues, s: *mut c_void) -> bool {
    if path.is_null() || v.is_null() {
        return false;
    }
    // SAFETY: the caller's path, values and subsystems; the C runtime's file.
    unsafe {
        let Some(mut file) = crt::File::open_shared(path) else { return false };
        let mut line = [0 as c_char; 128];
        let mut resolution = map_resolution::MapResolution::default();
        let mut main_hud_scale = hud_resolution::MainHudScale::default();
        let mut aux_hud_scale = hud_resolution::AuxHudScale::default();
        let mut streaming_cleanup = false;
        while file.gets(&mut line) {
            let text = core::ffi::CStr::from_ptr(line.as_ptr()).to_bytes();
            if let Some(value) = map_resolution::parse(text) {
                resolution = value;
            } else if let Some(value) = hud_resolution::parse_main(text) {
                main_hud_scale = value;
            } else if let Some(value) = hud_resolution::parse_aux(text) {
                aux_hud_scale = value;
            } else if let Some(value) = parse_streaming_cleanup(text) {
                streaming_cleanup = value;
            } else {
                live_controls::parse_line(line.as_ptr(), &mut *v, s);
            }
        }
        map_resolution::select(resolution);
        hud_resolution::select_main(main_hud_scale);
        hud_resolution::select_aux(aux_hud_scale);
        set_streaming_cleanup(streaming_cleanup);
    }
    true
}

/// The unit tests' stand-in for the C++ subsystems: none takes a line.
#[cfg(test)]
#[no_mangle]
extern "C" fn cvr_cpp_settings_parse_subsystem(_which: i32, _line: *const c_char, _s: *mut c_void) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_a_file() {
        let path = std::env::temp_dir().join(format!("cvr_settings_unit_{}.ini", std::process::id()));
        let mut text = b"\xEF\xBB\xBFxr_world_scale = 1.25\r\nxr_head_offset_x=0.5\nXR_NVIDIA_REFLEX = 2\n".to_vec();
        text.extend_from_slice(b"xr_scanner_frame=0.5,0.25,1\nxr_vrcam_cam_fields=ff\nxr_bd_push_transform=2\n");
        text.extend_from_slice(&[b'x'; 300]);
        text.extend_from_slice(b"\nxr_haptics=0\nxr_hidden\0x=1\n\x1Axr_world_scale=9\n");
        std::fs::write(&path, &text).unwrap();
        let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        let mut v: LiveControlsValues = unsafe { core::mem::zeroed() };
        assert!(unsafe { cvr_settings_parse_live_controls(c.as_ptr(), &mut v, core::ptr::null_mut()) });
        assert_eq!(v.xrWorldScale, 0.0, "the BOM keeps the first line from matching, and nothing after Ctrl-Z is read");
        assert_eq!(v.xrHeadOffsetX, 0.5);
        assert_eq!(v.nvidiaReflex, 2);
        assert_eq!(v.xrScannerSlots[..3], [0.5, 0.25, 1.0]);
        assert_eq!(v.xrVrcamCamFields, 0xF);
        assert_eq!(v.xrBdPushTransform, 2);
        let _ = std::fs::remove_file(&path);
        // A file that cannot be opened changes nothing (and closes nothing: fclose(NULL) is a fail-fast).
        let before = v;
        assert!(!unsafe { cvr_settings_parse_live_controls(c.as_ptr(), &mut v, core::ptr::null_mut()) });
        assert_eq!(unsafe { core::slice::from_raw_parts(&raw const v as *const u8, core::mem::size_of_val(&v)) },
                   unsafe { core::slice::from_raw_parts(&raw const before as *const u8, core::mem::size_of_val(&before)) });
    }
}

