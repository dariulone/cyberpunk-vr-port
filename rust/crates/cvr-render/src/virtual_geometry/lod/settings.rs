//! `xr_virtual_geometry` (vrport.ini and the overlay's UPSCALING & SHADING): 0 off, anything else on. There is one path
//! behind it, mode 7 (groups/mod.rs); a number from 2 to 8 is an older file's, which said how much farther the engine's finer
//! LODs were kept, and is on like 1.
//!
//! The exports stay what the frame reads: a change of the setting is written into them once, so a live value set from
//! outside holds until the next one.
use core::ffi::{c_char, CStr};
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// The setting now in force (off by default).
static SETTING: AtomicBool = AtomicBool::new(false);

pub fn setting() -> bool {
    SETTING.load(Relaxed)
}
pub fn set(on: bool) {
    use crate::virtual_geometry::{groups, CyberpunkVR_VirtualGeometryMode as Mode};
    if SETTING.swap(on, Relaxed) == on {
        return;
    }
    Mode.store(if on { groups::MODE } else { 0 }, Relaxed);
}
/// The key from the ini's text (the poller calls this when the file changed).
pub fn read_ini(path: *const c_char) {
    if path.is_null() {
        return;
    }
    // SAFETY: the poller's NUL-terminated path.
    let path = unsafe { CStr::from_ptr(path) }.to_string_lossy().into_owned();
    if let Ok(text) = std::fs::read(&path) {
        set(parse(&String::from_utf8_lossy(&text)));
    }
}
fn parse(text: &str) -> bool {
    let of = |line: &str| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "xr_virtual_geometry").then(|| value.trim().parse::<u32>().unwrap_or(0) != 0)
    };
    text.lines().filter_map(of).last().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_missing_key_is_off_a_broken_or_zero_key_is_off_and_every_older_number_is_on() {
        for (text, on) in [
            ("xr_vrs=2\nxr_virtual_geometry=1\n", true),
            ("xr_virtual_geometry = 2\r\n", true),
            ("xr_virtual_geometry=8\n", true),
            ("xr_virtual_geometry=100\n", true),
            ("xr_vrs=2\n", false),
            ("", false),
            ("xr_virtual_geometry=0\n", false),
            ("xr_virtual_geometry=-1\n", false),
            ("xr_virtual_geometry=on\n", false),
            ("xr_virtual_geometry=4\nxr_virtual_geometry=0\n", false),
        ] {
            assert_eq!(parse(text), on, "{text}");
        }
    }
    #[test]
    fn the_key_is_one_switch_for_one_path() {
        use crate::virtual_geometry::{groups, CyberpunkVR_VirtualGeometryMode as Mode};
        let (mode, was) = (Mode.load(Relaxed), setting());
        SETTING.store(false, Relaxed);
        Mode.store(0, Relaxed);
        for n in 1..=8 {
            set(parse(&format!("xr_virtual_geometry={n}\n")));
            assert_eq!((Mode.load(Relaxed), setting()), (groups::MODE, true));
            set(false);
            assert_eq!((Mode.load(Relaxed), setting()), (0, false), "off again after {n}");
        }
        // a live value set from outside holds until the key changes
        Mode.store(groups::MODE, Relaxed);
        set(parse("xr_virtual_geometry=0\n"));
        assert_eq!(Mode.load(Relaxed), groups::MODE);
        set(parse("xr_vrs=2\n"));
        assert_eq!(Mode.load(Relaxed), groups::MODE, "missing key (default off) while already off changes nothing");
        set(true);
        Mode.store(0, Relaxed);
        set(parse("xr_virtual_geometry=3\n"));
        assert_eq!(Mode.load(Relaxed), 0, "the same setting read once more changes nothing");
        SETTING.store(was, Relaxed);
        Mode.store(mode, Relaxed);
    }
}
