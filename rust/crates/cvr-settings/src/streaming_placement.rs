//! Startup option formerly read from the C++ build's vrport-vram.ini.
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use cvr_host::paths::{self, Folder};
use windows_sys::Win32::System::WindowsProgramming::{GetPrivateProfileIntW, WritePrivateProfileStringW};

const SECTION: windows_sys::core::PCWSTR = windows_sys::core::w!("VRAM");
const PLACED: windows_sys::core::PCWSTR = windows_sys::core::w!("xr_streaming_placed");

struct Settings {
    startup: bool,
    saved: bool,
}

fn ini_path() -> Vec<u16> {
    wide_path(&paths::file(Folder::Config, "vrport-vram.ini"))
}
fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}
fn read(path: &[u16]) -> bool {
    unsafe { GetPrivateProfileIntW(SECTION, PLACED, 1, path.as_ptr()) != 0 }
}
fn write(path: &[u16], placed: bool) -> bool {
    let value = [if placed { b'1' } else { b'0' } as u16, 0];
    unsafe {
        WritePrivateProfileStringW(SECTION, PLACED, value.as_ptr(), path.as_ptr()) != 0
    }
}
fn settings() -> std::sync::MutexGuard<'static, Settings> {
    static SETTINGS: OnceLock<Mutex<Settings>> = OnceLock::new();
    SETTINGS.get_or_init(|| {
        let saved = read(&ini_path());
        Mutex::new(Settings { startup: saved, saved })
    }).lock().unwrap_or_else(|error| error.into_inner())
}

/// The choice for this process followed by the choice saved for the next launch.
pub fn choices() -> (bool, bool) {
    let s = settings();
    (s.startup, s.saved)
}

/// Save the one key. A failed write leaves the displayed selection unchanged.
pub fn save(placed: bool) -> bool {
    let mut s = settings();
    if s.saved == placed {
        return true;
    }
    if !write(&ini_path(), placed) {
        return false;
    }
    s.saved = placed;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_the_legacy_file_and_preserves_other_keys() {
        let path = std::env::temp_dir().join(format!("cvr-streaming-{}.ini", std::process::id()));
        std::fs::write(&path, "[VRAM]\r\nxr_vram_census=1\r\n[Other]\r\nkey=value\r\n").unwrap();
        let wide = wide_path(&path);
        assert!(read(&wide));
        assert!(write(&wide, false));
        assert!(!read(&wide));
        let contents = std::fs::read_to_string(&path).unwrap();
        assert!(contents.contains("xr_vram_census=1"));
        assert!(contents.contains("key=value"));
        assert!(write(&wide, true));
        assert!(read(&wide));
        std::fs::remove_file(path).unwrap();
    }
}
