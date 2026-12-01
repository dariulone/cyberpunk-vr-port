//! Dual `UserSettings.json` profiles (`UserSettings.vr.json` / `UserSettings.desktop.json`) beside the game's file.

use crate::game_settings;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const VR_PROFILE: &str = "UserSettings.vr.json";
const DESKTOP_PROFILE: &str = "UserSettings.desktop.json";
const STATE_FILE: &str = "UserSettings.vrport-profile.ini";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Vr,
    Desktop,
}

impl Mode {
    fn as_str(self) -> &'static str { if self == Mode::Vr { "vr" } else { "desktop" } }
    fn file_name(self) -> &'static str { if self == Mode::Vr { VR_PROFILE } else { DESKTOP_PROFILE } }
    fn state_bytes(self) -> &'static [u8] { if self == Mode::Vr { b"active=vr\n" } else { b"active=desktop\n" } }
}

fn push_log(lines: &mut Vec<String>, msg: impl std::fmt::Display) {
    lines.push(format!("[settings-profile] {}\n", msg.to_string().trim_end_matches(['\r', '\n'])));
}

fn to_wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().collect()
}

fn read_valid(path: &Path) -> Option<Vec<u8>> {
    let bytes = game_settings::read_player_bytes(&to_wide(path))?;
    game_settings::validate_bytes(&bytes).ok()?;
    Some(bytes)
}

fn save_if_changed(path: &Path, bytes: &[u8]) -> Result<bool, String> {
    let wide = to_wide(path);
    if game_settings::read_player_bytes(&wide).as_deref() == Some(bytes) {
        return Ok(false);
    }
    game_settings::write_bytes_atomically(&wide, bytes)?;
    Ok(true)
}

fn parse_state(path: &Path) -> Option<Mode> {
    let raw = game_settings::read_player_bytes(&to_wide(path))?;
    let mut found = None;
    for line in std::str::from_utf8(&raw).ok()?.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with(['#', ';'])) {
        if let Some((k, v)) = line.split_once('=') {
            if k.trim().eq_ignore_ascii_case("active") {
                found = match v.trim().to_ascii_lowercase().as_str() {
                    "vr" => Some(Mode::Vr),
                    "desktop" => Some(Mode::Desktop),
                    _ => None,
                };
            }
        }
    }
    found
}

fn newest_valid_pre_vr_backup(dir: &Path) -> Option<Vec<u8>> {
    let mut candidates: Vec<(Option<SystemTime>, String, PathBuf)> = std::fs::read_dir(dir)
        .ok()?.flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            (meta.is_file() && name.starts_with("usersettings.pre-vr-") && name.ends_with(".json"))
                .then(|| (meta.modified().ok(), name, e.path()))
        })
        .collect();
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    candidates.into_iter().find_map(|(_, _, p)| read_valid(&p))
}

/// Switches or initializes `UserSettings.json` between VR and Desktop profiles before game boot.
pub fn apply_for_launch<F>(
    player_settings_path: &Path,
    resolve_vr_preset: F,
    target: Mode,
    first_launch_pending: bool,
    previous_vr_enabled: bool,
) -> Vec<String>
where
    F: FnOnce() -> Option<PathBuf>,
{
    let mut logs = Vec::new();
    if std::fs::symlink_metadata(player_settings_path).is_err() {
        push_log(&mut logs, "UserSettings.json does not exist yet -- profile tracking deferred.");
        return logs;
    }
    let dir = player_settings_path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let (state_path, vr_path, player_wide) = (dir.join(STATE_FILE), dir.join(VR_PROFILE), to_wide(player_settings_path));

    let Some(cur) = read_valid(player_settings_path) else {
        push_log(&mut logs, "UserSettings.json is invalid or unreadable; preserving saved profiles.");
        let target_path = dir.join(target.file_name());
        if let Some(good) = read_valid(&target_path) {
            match game_settings::write_bytes_atomically(&player_wide, &good) {
                Ok(()) => {
                    let _ = save_if_changed(&state_path, target.state_bytes());
                    push_log(&mut logs, format!("Restored UserSettings.json from {}.", target_path.display()));
                }
                Err(e) => push_log(&mut logs, format!("Failed to restore {} profile ({e}).", target.as_str())),
            }
        }
        return logs;
    };

    let state = parse_state(&state_path);
    let owner = if state.is_none() && first_launch_pending {
        let _ = std::fs::remove_file(&vr_path);
        Mode::Desktop
    } else {
        state.unwrap_or(if previous_vr_enabled { Mode::Vr } else { Mode::Desktop })
    };
    if let Err(e) = save_if_changed(&dir.join(owner.file_name()), &cur) {
        push_log(&mut logs, format!("Failed to save {} profile ({e}); aborting.", owner.as_str()));
        return logs;
    }

    if target == owner {
        let _ = save_if_changed(&state_path, target.state_bytes());
        return logs;
    }

    let target_path = dir.join(target.file_name());
    let target_bytes = match read_valid(&target_path) {
        Some(bytes) => bytes,
        None => {
            let seeded = match target {
                Mode::Desktop => newest_valid_pre_vr_backup(dir).unwrap_or_else(|| cur.clone()),
                Mode::Vr if !first_launch_pending => resolve_vr_preset()
                    .and_then(|p| game_settings::read_player_bytes(&to_wide(&p)))
                    .and_then(|preset| { let m = game_settings::merge(&cur, &preset); m.ok.then_some(m.json) })
                    .unwrap_or_else(|| cur.clone()),
                Mode::Vr => cur.clone(),
            };
            if let Err(e) = save_if_changed(&target_path, &seeded) {
                push_log(&mut logs, format!("Failed to seed {} profile ({e}); aborting.", target.as_str()));
                return logs;
            }
            seeded
        }
    };
    if let Err(e) = game_settings::write_bytes_atomically(&player_wide, &target_bytes) {
        push_log(&mut logs, format!("Failed to install {} profile ({e}).", target.as_str()));
        return logs;
    }
    if let Err(e) = save_if_changed(&state_path, target.state_bytes()) {
        let _ = game_settings::write_bytes_atomically(&player_wide, &cur);
        push_log(&mut logs, format!("Failed to update {} ({e}); rolled back UserSettings.json.", state_path.display()));
        return logs;
    }
    push_log(&mut logs, format!("Switched UserSettings.json from {} to {}.", owner.as_str(), target.as_str()));
    logs
}

/// Syncs `UserSettings.vr.json` immediately after first-launch preset merge and launch window-mode edits.
pub fn sync_active_vr_profile(player_settings_path: &Path) -> Vec<String> {
    let mut logs = Vec::new();
    let dir = player_settings_path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    if parse_state(&dir.join(STATE_FILE)) != Some(Mode::Vr) {
        return logs;
    }
    if let Some(bytes) = read_valid(player_settings_path) {
        let vr_path = dir.join(VR_PROFILE);
        match save_if_changed(&vr_path, &bytes) {
            Ok(true) => push_log(&mut logs, format!("Synced post-boot VR settings to {}.", vr_path.display())),
            Ok(false) => {}
            Err(e) => push_log(&mut logs, format!("Failed to sync VR profile ({e}).")),
        }
    }
    logs
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU32 = AtomicU32::new(0);
            let p = std::env::temp_dir().join(format!("cvr_prof_{label}_{}_{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn file(&self, n: &str) -> PathBuf { self.0.join(n) }
    }
    impl Drop for TempDir {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
    }

    fn settings(mode: &str, idx: i64, dlss: bool, telemetry: bool) -> Vec<u8> {
        format!(
            "{{\"data\":[{{\"group_name\":\"/video/display\",\"options\":[{{\"name\":\"WindowMode\",\"type\":\"string_list\",\"is_dynamic\":false,\"value\":\"{mode}\",\"index\":{idx},\"values\":[\"Windowed\",\"BorderlessWindowed\",\"Fullscreen\"]}}]}},{{\"group_name\":\"/graphics/basic\",\"options\":[{{\"name\":\"DLSS\",\"type\":\"bool\",\"value\":{dlss}}}]}},{{\"group_name\":\"/gameplay/misc\",\"options\":[{{\"name\":\"EnableTelemetry\",\"type\":\"bool\",\"value\":{telemetry}}}]}}]}}\n"
        ).into_bytes()
    }
    fn opt(p: &Path, g: &[u8], n: &[u8]) -> String {
        String::from_utf8(game_settings::get(&to_wide(p), g, n)).unwrap()
    }

    #[test]
    fn fresh_install_round_trip_preserves_independent_profiles() {
        let dir = TempDir::new("roundtrip");
        let (player, preset) = (dir.file("UserSettings.json"), dir.file("preset.json"));
        let (desk0, desk1, vr1) = (settings("Fullscreen", 2, true, true), settings("Windowed", 0, true, true), settings("BorderlessWindowed", 1, true, true));
        std::fs::write(&player, &desk0).unwrap();
        std::fs::write(&preset, settings("BorderlessWindowed", 1, false, false)).unwrap();

        apply_for_launch(&player, || None, Mode::Desktop, true, true);
        assert_eq!((std::fs::read(dir.file(DESKTOP_PROFILE)).unwrap(), std::fs::read(dir.file(STATE_FILE)).unwrap()), (desk0, b"active=desktop\n".to_vec()));

        std::fs::write(&player, &desk1).unwrap();
        apply_for_launch(&player, || Some(preset.clone()), Mode::Vr, true, false);
        assert!(game_settings::install(&to_wide(&preset), &to_wide(&player)).ok);
        sync_active_vr_profile(&player);
        assert_eq!(opt(&dir.file(VR_PROFILE), b"/video/display", b"WindowMode"), "BorderlessWindowed");
        assert_eq!(opt(&dir.file(VR_PROFILE), b"/graphics/basic", b"DLSS"), "false");
        assert_eq!(opt(&dir.file(VR_PROFILE), b"/gameplay/misc", b"EnableTelemetry"), "true");

        std::fs::write(&player, &vr1).unwrap();
        apply_for_launch(&player, || None, Mode::Desktop, false, true);
        assert_eq!(std::fs::read(&player).unwrap(), desk1);
        apply_for_launch(&player, || None, Mode::Vr, false, false);
        assert_eq!(std::fs::read(&player).unwrap(), vr1);
    }

    #[test]
    fn upgrade_seeds_from_newest_valid_backup_and_resolves_vr_preset_lazily() {
        let dir = TempDir::new("upgrade");
        let (player, preset) = (dir.file("UserSettings.json"), dir.file("UserSettings_LowVram.json"));
        let (vr0, desk_old, desk_new) = (settings("BorderlessWindowed", 1, false, true), settings("Windowed", 0, true, true), settings("Fullscreen", 2, true, true));
        std::fs::write(&player, &vr0).unwrap();
        std::fs::write(&preset, settings("BorderlessWindowed", 1, false, false)).unwrap();
        let (bak_old, bak_new, bak_bad) = (dir.file("UserSettings.pre-vr-1.json"), dir.file("UserSettings.pre-vr-2.json"), dir.file("UserSettings.pre-vr-9.json"));
        std::fs::write(&bak_old, &desk_old).unwrap();
        std::fs::write(&bak_new, &desk_new).unwrap();
        std::fs::write(&bak_bad, b"{corrupt").unwrap();
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for (p, dt) in [(&bak_old, 0), (&bak_new, 10), (&bak_bad, 20)] {
            std::fs::File::options().write(true).open(p).unwrap().set_modified(t0 + Duration::from_secs(dt)).unwrap();
        }

        let mut calls = 0usize;
        apply_for_launch(&player, || { calls += 1; Some(preset.clone()) }, Mode::Desktop, false, true);
        assert_eq!((calls, std::fs::read(&player).unwrap()), (0, desk_new));
        apply_for_launch(&player, || { calls += 1; Some(preset.clone()) }, Mode::Vr, false, false);
        assert_eq!((calls, std::fs::read(&player).unwrap()), (0, vr0));

        apply_for_launch(&player, || { calls += 1; None }, Mode::Desktop, false, true);
        std::fs::write(dir.file(VR_PROFILE), b"{bad").unwrap();
        apply_for_launch(&player, || { calls += 1; Some(preset.clone()) }, Mode::Vr, false, false);
        assert_eq!(calls, 1);
        assert_eq!(opt(&player, b"/video/display", b"WindowMode"), "BorderlessWindowed");
        assert_eq!(opt(&player, b"/graphics/basic", b"DLSS"), "false");
        assert_eq!(opt(&player, b"/gameplay/misc", b"EnableTelemetry"), "true");
    }

    #[test]
    fn clean_reinstall_preserves_post_uninstall_desktop_and_clears_stale_vr() {
        let dir = TempDir::new("reinstall");
        let (player, post) = (dir.file("UserSettings.json"), settings("Windowed", 0, true, true));
        std::fs::write(&player, &post).unwrap();
        std::fs::write(dir.file(DESKTOP_PROFILE), settings("Fullscreen", 2, true, true)).unwrap();
        std::fs::write(dir.file(VR_PROFILE), settings("BorderlessWindowed", 1, false, false)).unwrap();

        apply_for_launch(&player, || None, Mode::Desktop, true, true);
        assert_eq!((std::fs::read(&player).unwrap(), std::fs::read(dir.file(DESKTOP_PROFILE)).unwrap()), (post.clone(), post.clone()));
        assert!(!dir.file(VR_PROFILE).exists());
        assert_eq!(std::fs::read(dir.file(STATE_FILE)).unwrap(), b"active=desktop\n");

        apply_for_launch(&player, || None, Mode::Vr, true, false);
        assert_eq!((std::fs::read(dir.file(VR_PROFILE)).unwrap(), std::fs::read(dir.file(STATE_FILE)).unwrap()), (post, b"active=vr\n".to_vec()));
    }

    #[test]
    fn missing_defers_and_corrupt_restores_without_clobbering_profiles() {
        let dir = TempDir::new("corrupt");
        let player = dir.file("UserSettings.json");
        apply_for_launch(&player, || None, Mode::Desktop, true, true);
        assert!(!dir.file(STATE_FILE).exists());

        let (vr, desk) = (settings("BorderlessWindowed", 1, false, true), settings("Fullscreen", 2, true, true));
        std::fs::write(dir.file(VR_PROFILE), &vr).unwrap();
        std::fs::write(dir.file(DESKTOP_PROFILE), &desk).unwrap();
        std::fs::write(dir.file(STATE_FILE), b"active=vr\n").unwrap();
        std::fs::write(&player, b"{\"data\": \"truncated").unwrap();

        apply_for_launch(&player, || None, Mode::Desktop, false, true);
        assert_eq!((std::fs::read(&player).unwrap(), std::fs::read(dir.file(VR_PROFILE)).unwrap()), (desk, vr));
        assert_eq!(std::fs::read(dir.file(STATE_FILE)).unwrap(), b"active=desktop\n");
    }
}
