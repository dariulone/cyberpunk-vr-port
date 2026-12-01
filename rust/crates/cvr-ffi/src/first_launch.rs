//! FIRST LAUNCH: the game settings this port was tuned against, and the borderless window of every launch (formerly
//! src/Core/FirstLaunch.cpp; that file keeps the C++ build's copy and the Rust build's seams).
//!
//! Cyberpunk's own settings are a single JSON under %LOCALAPPDATA%\CD Projekt Red\Cyberpunk 2077\UserSettings.json,
//! and what a fresh install puts there is shaped for a monitor. So the port ships the settings it was developed and
//! measured against and installs them ONCE: first_launch in vrport.ini reads the way it is named -- 1 means "do it" --
//! and it is CLEARED to 0 only after the merge has succeeded, so a failure retries next launch. From then on the file
//! belongs to the player. Called from the plugin's load (the port's Main(Load), at the start of the game's WinMain),
//! before the game reads its settings: what is written here holds for this very launch (checked 2026-11-28: WindowMode
//! written Windowed -> BorderlessWindowed here, the game's window came up borderless in the same launch).
//!
//! Every launch starts in the game's own borderless window mode (/video/display WindowMode = BorderlessWindowed, list
//! index 1): the monitor shows the headset's picture in a window the port fits, and a framed window puts a caption and
//! borders round it.
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use cvr_host::log;
use cvr_settings::game_settings;

/// What the C++ half hands over: the live controls' first_launch and their preparation (InitRuntimePaths,
/// EnsureLiveControlFileExists, PollLiveControls).
#[repr(C)]
pub struct Runtime {
    pub first_launch: *mut i32,
    pub prepare: Option<unsafe extern "C" fn()>,
}

/// Rewrites the one key in vrport.ini: PersistLiveControlsUiState rewrites the whole file, but only when the overlay
/// saves; this has to survive a launch where the player never opens it.
fn write_flag(path: &Path, value: i32) -> bool {
    let raw = std::fs::read(path).unwrap_or_default();
    std::fs::write(path, cvr_settings::first_launch::rewrite_flag(&raw, value)).is_ok()
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().collect()
}

fn exists(path: &Path) -> bool {
    let z: Vec<u16> = wide(path).into_iter().chain(Some(0)).collect();
    // SAFETY: a NUL-terminated path.
    unsafe {
        windows_sys::Win32::Storage::FileSystem::GetFileAttributesW(z.as_ptr())
            != windows_sys::Win32::Storage::FileSystem::INVALID_FILE_ATTRIBUTES
    }
}

/// %LOCALAPPDATA%\CD Projekt Red\Cyberpunk 2077\UserSettings.json, or None without LOCALAPPDATA (or one too long).
fn player_settings() -> Option<PathBuf> {
    let file = game_settings::player_settings_file();
    (!file.is_empty()).then(|| PathBuf::from(OsString::from_wide(&file)))
}

/// ApplyLaunchWindowMode: the game's borderless window, written before the game reads its settings.
#[no_mangle]
pub extern "C" fn cvr_launch_window_mode_apply() {
    let Some(player) = player_settings() else {
        return;
    };
    if !exists(&player) {
        return; // the game writes it first
    }
    // The launcher's windowed outputs (cvr_settings::desktop_window) start in the game's Windowed mode instead: a
    // framed window the player sizes, which the port then leaves alone. The plugin's load shows the launcher first
    // (choose_vr_launch), so this is the choice just made.
    let free = cvr_settings::desktop_window::free();
    let (mode, index): (&[u8], i32) = if free { (b"Windowed", 0) } else { (b"BorderlessWindowed", 1) };
    let set = game_settings::set(&wide(&player), b"/video/display", b"WindowMode", mode, index);
    if !set.ok {
        log!("WindowMode: {} -- left as it is\n", set.error);
    } else if set.changed {
        log!(
            "WindowMode: {} -> {} for this launch\n",
            String::from_utf8_lossy(&set.previous),
            String::from_utf8_lossy(mode)
        );
    }
}

/// Below this much dedicated video memory the first launch installs the lighter preset. A "12 GB" card reports
/// 12 GiB (12288 MB) or a little under it (reserved memory), an "11 GB" one 11264 MB: the line sits between them.
const LOW_VRAM_BELOW_MB: u64 = 11776;

/// Picks `UserSettings_LowVram.json` over `UserSettings.json` when dedicated VRAM is below 12 GB.
fn select_shipped_vr_preset(log_prefix: &str) -> PathBuf {
    let default = cvr_host::paths::file(cvr_host::paths::Folder::Config, "UserSettings.json");
    let vram = cvr_xr::session::largest_dedicated_vram_mb();
    let low = cvr_host::paths::file(cvr_host::paths::Folder::Config, "UserSettings_LowVram.json");
    match &vram {
        Some((mb, name)) if *mb < LOW_VRAM_BELOW_MB && exists(&low) => {
            log!(
                "{log_prefix}: {name} has {mb} MB of video memory (under 12 GB) -- the lighter preset {}\n",
                low.display()
            );
            low
        }
        Some((mb, name)) => {
            log!("{log_prefix}: {name} has {mb} MB of video memory -- the standard preset\n");
            default
        }
        None => {
            log!("{log_prefix}: video memory unknown (DXGI) -- the standard preset\n");
            default
        }
    }
}

/// ApplyFirstLaunchGameSettings: the shipped preset merged into the player's settings, once.
///
/// # Safety
/// `runtime` holds the C++ half's live first_launch and their preparation.
#[no_mangle]
pub unsafe extern "C" fn cvr_first_launch_apply(runtime: *const Runtime) {
    // SAFETY: as the caller vouches.
    let Some(rt) = (unsafe { runtime.as_ref() }) else {
        return;
    };
    if let Some(prepare) = rt.prepare {
        // SAFETY: the C++ half's own preparation.
        unsafe { prepare() };
    }
    // Once installed, game settings belong to the player.
    // SAFETY: the live controls' field.
    if rt.first_launch.is_null() || unsafe { core::ptr::read_volatile(rt.first_launch) } == 0 {
        return;
    }
    // The shipped copy sits in the plugin's config folder: under 12 GB of video memory its lighter twin (medium
    // textures, screen-space reflections and ambient occlusion off), when the release has it.
    let src = select_shipped_vr_preset("FirstLaunch");
    if !exists(&src) {
        log!(
            "FirstLaunch: no shipped UserSettings.json in the plugin's config folder ({}) -- nothing to do, leaving first_launch=1\n",
            src.display()
        );
        return;
    }
    let Some(dst) = player_settings() else {
        log!("FirstLaunch: LOCALAPPDATA unavailable or too long -- settings not installed\n");
        return;
    };
    // Absent means the game has never written its settings here.
    if !exists(&dst) {
        log!(
            "FirstLaunch: {} does not exist yet -- run the game once, then this applies\n",
            dst.display()
        );
        return;
    }
    let installed = game_settings::install(&wide(&src), &wide(&dst));
    if !installed.ok {
        log!(
            "FirstLaunch: {} -- leaving first_launch=1\n",
            installed.error
        );
        return;
    }
    // Clear the one-shot flag only after successful installation.
    let flagged = write_flag(
        &cvr_host::paths::file(cvr_host::paths::Folder::Config, "vrport.ini"),
        0,
    );
    if flagged {
        // SAFETY: as above.
        unsafe { core::ptr::write_volatile(rt.first_launch, 0) };
    }
    let backup = if installed.backup.is_empty() {
        "(already matched)".to_owned()
    } else {
        OsString::from_wide(&installed.backup)
            .to_string_lossy()
            .into_owned()
    };
    log!(
        "FirstLaunch: merged {} VR game settings; personal settings preserved\n             from {}\n             to   {}\n             previous settings kept at {}\n             first_launch=0 {} -- the game reads them in this launch\n",
        installed.changed,
        src.display(),
        dst.display(),
        backup,
        if flagged { "written to vrport.ini" } else { "COULD NOT BE WRITTEN (will retry)" }
    );
    for skipped in &installed.skipped {
        log!(
            "FirstLaunch: preset's {} not applied (not in this game build, or a value it would not read)\n",
            String::from_utf8_lossy(skipped)
        );
    }
}

/// Switches or initializes `UserSettings.json` between VR and Desktop profiles before game boot.
#[cfg_attr(not(all(feature = "plugin", feature = "vrik")), allow(dead_code))]
pub(crate) fn apply_launch_settings_profile(vr: bool, previous_vr_enabled: bool) {
    let Some(player) = player_settings() else {
        log!("[settings-profile] LOCALAPPDATA unavailable or too long -- profile switching skipped.\n");
        return;
    };
    let raw = std::fs::read(cvr_host::paths::file(cvr_host::paths::Folder::Config, "vrport.ini")).ok();
    let pending = cvr_settings::first_launch::is_pending(raw.as_deref());
    let mode = if vr { cvr_settings::settings_profile::Mode::Vr } else { cvr_settings::settings_profile::Mode::Desktop };
    let resolve = || {
        if !vr { return None; }
        let preset = select_shipped_vr_preset("[settings-profile]");
        exists(&preset).then_some(preset)
    };
    for line in cvr_settings::settings_profile::apply_for_launch(&player, resolve, mode, pending, previous_vr_enabled) {
        cvr_host::log::write(&line);
    }
}

/// Updates `UserSettings.vr.json` after first-launch preset merge and launch window-mode edits.
#[cfg_attr(not(all(feature = "plugin", feature = "vrik")), allow(dead_code))]
pub(crate) fn sync_vr_settings_profile_after_boot() {
    if let Some(player) = player_settings() {
        for line in cvr_settings::settings_profile::sync_active_vr_profile(&player) {
            cvr_host::log::write(&line);
        }
    }
}
