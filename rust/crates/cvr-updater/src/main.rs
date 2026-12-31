//! cvr-updater: phase 2 of the launcher's self-update, as a process that outlives the game.
//!
//! The launcher (cvr-settings/src/updater.rs) downloads the release zip but cannot install it: the DLL
//! lives inside the game process and cannot replace its own files. This binary runs the install after
//! the game exits: wait for the game to close, keep the player's settings, remove the installed
//! version, unpack the release, put the settings back, start the game again.
//!
//! usage: cvr-updater --parent <pid> --game <root> --zip <file> --tag <ver> [--no-restart] [--keep-temps]
//!
//! `--parent 0` skips the wait; `--no-restart` and `--keep-temps` are for tests. The removal list
//! mirrors UNINSTALL.bat; the settings rules mirror autoupdate.bat: keep config (full tree), the lua
//! settings (*.cfg *.json *.ini) and legacy; put back only the files the release does not ship,
//! config top level only, never UserSettings*.json or archive.yaml.
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// The folders and files UNINSTALL.bat removes, relative to the game's root.
const REMOVE_DIRS: [&str; 3] = [
    "cyberpunkvrport",
    r"red4ext\plugins\CyberpunkVR_Stereo",
    r"red4ext\plugins\cyberpunkvrport",
];
const REMOVE_FILES: [&str; 8] = [
    r"bin\x64\nvngx_dlssnr.dll",
    r"bin\x64\openvr_api.dll",
    r"engine\config\platform\pc\vrcam_cpu_tweaks.ini",
    r"bin\x64\vrport.ini",
    r"bin\x64\vrport-launcher.ini",
    r"bin\x64\cyberpunkvrport.log",
    r"r6\input\CyberpunkVRPort_ScannerHud.xml",
    r"r6\input\CyberpunkVRPort_PhotoMode.xml",
];

struct Args {
    parent: u32,
    game: PathBuf,
    zip: PathBuf,
    tag: String,
    no_restart: bool,
    keep_temps: bool,
}

fn parse_args() -> Result<Args, String> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut a: Args = Args { parent: 0, game: PathBuf::new(), zip: PathBuf::new(), tag: String::new(), no_restart: false, keep_temps: false };
    let mut i = 0usize;
    while i < argv.len() {
        let flag = argv[i].as_str().to_string();
        let val = |i: &mut usize| -> Result<String, String> {
            *i += 1;
            argv.get(*i).cloned().ok_or_else(|| format!("{flag} needs a value"))
        };
        match flag.as_str() {
            "--parent" => a.parent = val(&mut i)?.parse().map_err(|_| "--parent is not a number".to_string())?,
            "--game" => a.game = PathBuf::from(val(&mut i)?),
            "--zip" => a.zip = PathBuf::from(val(&mut i)?),
            "--tag" => a.tag = val(&mut i)?,
            "--no-restart" => a.no_restart = true,
            "--keep-temps" => a.keep_temps = true,
            other => return Err(format!("unknown argument {other}")),
        }
        i += 1;
    }
    if a.game.as_os_str().is_empty() || a.zip.as_os_str().is_empty() || a.tag.is_empty() {
        return Err("usage: cvr-updater --parent <pid> --game <root> --zip <file> --tag <ver> [--no-restart] [--keep-temps]".into());
    }
    if !a.game.join("bin").join("x64").join("Cyberpunk2077.exe").exists() {
        return Err(format!("the game's executable is not under {}", a.game.display()));
    }
    if !a.zip.exists() {
        return Err(format!("the release zip is missing: {}", a.zip.display()));
    }
    Ok(a)
}

fn step(n: u8, text: &str) {
    println!("  [{n}/5] {text} ...");
    let _ = io::stdout().flush();
}

fn fail(text: &str) -> ! {
    eprintln!("\n  {text}\n  Nothing more was changed; the launcher offers the update again.");
    std::process::exit(1)
}

// ---- the copy helpers, with the same rules the batch applies ------------------------------------------------------------------------------

/// Copy `from` into `to` (created), keeping the tree shape. `deep` walks subfolders; `accept(name)` filters
/// files; `only_missing` skips a file the destination already has (the batch's /XC /XN /XO together).
fn copy_tree(from: &Path, to: &Path, deep: bool, top_only: bool, only_missing: bool, accept: &dyn Fn(&str) -> bool) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            if deep && !top_only {
                copy_tree(&entry.path(), &to.join(&name), deep, false, only_missing, accept)?;
            }
            continue;
        }
        if !accept(&name) {
            continue;
        }
        let dest = to.join(&name);
        if only_missing && dest.exists() {
            continue;
        }
        fs::copy(&entry.path(), &dest)?;
    }
    Ok(())
}

fn is_lua_setting(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".cfg") || lower.ends_with(".json") || lower.ends_with(".ini")
}

fn keep_settings(game: &Path, saved: &Path) -> io::Result<()> {
    let cfg = game.join("cyberpunkvrport").join("config");
    if cfg.exists() {
        copy_tree(&cfg, &saved.join("config"), true, false, false, &|_| true)?;
    }
    let lua = game.join("cyberpunkvrport").join("lua");
    if lua.exists() {
        copy_tree(&lua, &saved.join("lua"), true, false, false, &is_lua_setting)?;
    }
    let legacy = game.join("cyberpunkvrport").join("legacy");
    if legacy.exists() {
        copy_tree(&legacy, &saved.join("legacy"), true, false, false, &|_| true)?;
    }
    Ok(())
}

fn put_settings_back(saved: &Path, game: &Path) -> io::Result<()> {
    let cfg = saved.join("config");
    if cfg.exists() {
        // the top level only, never a file the release ships (an old tweak or preset stays out)
        copy_tree(&cfg, &game.join("cyberpunkvrport").join("config"), false, true, true, &|name| {
            let lower = name.to_ascii_lowercase();
            !(lower.starts_with("usersettings") && lower.ends_with(".json")) && lower != "archive.yaml"
        })?;
    }
    if saved.join("lua").exists() {
        copy_tree(&saved.join("lua"), &game.join("cyberpunkvrport").join("lua"), true, false, true, &|_| true)?;
    }
    if saved.join("legacy").exists() {
        copy_tree(&saved.join("legacy"), &game.join("cyberpunkvrport").join("legacy"), true, false, true, &|_| true)?;
    }
    Ok(())
}

fn remove_installed(game: &Path) -> io::Result<()> {
    for dir in REMOVE_DIRS {
        let p = game.join(dir);
        if p.exists() {
            fs::remove_dir_all(&p)?;
        }
    }
    for file in REMOVE_FILES {
        let p = game.join(file);
        if p.exists() {
            fs::remove_file(&p)?;
        }
    }
    Ok(())
}

fn unpack(zip: &Path, game: &Path) -> Result<(), String> {
    let file = fs::File::open(zip).map_err(|e| format!("cannot open {}: {e}", zip.display()))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("the zip is not readable: {e}"))?;
    archive.extract(game).map_err(|e| format!("cannot unpack into {}: {e}", game.display()))?;
    if !game.join("cyberpunkvrport").join("cyberpunkvrport.dll").exists() {
        return Err("the release has no cyberpunkvrport/cyberpunkvrport.dll".into());
    }
    Ok(())
}

// ---- the two steps only a detached process can do -----------------------------------------------------------------------------------------

/// Wait until the game's process is gone: poll its handle, the batch's tasklist loop as two Win32 calls.
#[cfg(windows)]
fn wait_for_parent(pid: u32) {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};
    if pid == 0 || pid == std::process::id() {
        return;
    }
    const SYNCHRONIZE: u32 = 0x0010_0000; // the access right, as a plain value (windows-sys types it per family)
    // SAFETY: OpenProcess with SYNCHRONIZE on the given pid; the handle is closed on every path.
    unsafe {
        let handle = OpenProcess(SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return; // the process is already gone: nothing to wait for
        }
        loop {
            match WaitForSingleObject(handle, 500) {
                WAIT_OBJECT_0 => break,
                WAIT_TIMEOUT => continue,
                _ => break, // abandoned or invalid: treat as gone
            }
        }
        let _ = CloseHandle(handle);
    }
}

#[cfg(not(windows))]
fn wait_for_parent(pid: u32) {
    // tests on the host: poll /proc like a Unix process supervisor would
    if pid == 0 || pid == std::process::id() {
        return;
    }
    let dir = PathBuf::from(format!("/proc/{pid}"));
    while dir.exists() {
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

/// Start the game again, its launcher opening with it (the batch's `start "" /d ...`).
#[cfg(windows)]
fn restart_game(game: &Path) -> Result<(), String> {
    use windows_sys::Win32::System::Threading::{CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW};
    let exe = game.join("bin").join("x64").join("Cyberpunk2077.exe");
    let wide = |s: &Path| -> Vec<u16> { s.to_string_lossy().encode_utf16().chain(Some(0)).collect() };
    let (mut cmd, mut dir) = (wide(&exe), wide(&exe.parent().unwrap_or(game)));
    // SAFETY: CreateProcessW with writable command lines and zeroed start-up structures.
    unsafe {
        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        if CreateProcessW(std::ptr::null(), cmd.as_mut_ptr(), std::ptr::null(), std::ptr::null(), 0, 0, std::ptr::null(), dir.as_mut_ptr(), &si, &mut pi) == 0 {
            return Err("the game did not start".into());
        }
        windows_sys::Win32::Foundation::CloseHandle(pi.hThread);
        windows_sys::Win32::Foundation::CloseHandle(pi.hProcess);
    }
    Ok(())
}

#[cfg(not(windows))]
fn restart_game(_game: &Path) -> Result<(), String> {
    Ok(()) // host tests never restart the game
}

fn main() -> ExitCode {
    let a = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("cvr-updater: {e}");
            return ExitCode::FAILURE;
        }
    };
    println!("\n  CyberpunkVRPort  --  updating to {}\n  ==============================================", a.tag);
    let work = a.zip.parent().unwrap_or(Path::new(".")).to_path_buf();
    let saved = work.join("settings");

    step(1, "Waiting for the game to close");
    wait_for_parent(a.parent);

    step(2, "Keeping your settings");
    let _ = fs::remove_dir_all(&saved);
    if let Err(e) = keep_settings(&a.game, &saved) {
        fail(&format!("Your settings could not be copied to {}: {e}", saved.display()));
    }

    step(3, "Removing the installed version");
    if let Err(e) = remove_installed(&a.game) {
        fail(&format!("the installed version could not be removed: {e}"));
    }

    step(4, &format!("Installing {}", a.tag));
    if let Err(e) = unpack(&a.zip, &a.game) {
        fail(&format!("the new version could not be unpacked into {}: {e}\n  Your settings are kept in {}", a.game.display(), saved.display()));
    }

    step(5, "Putting your settings back");
    if let Err(e) = put_settings_back(&saved, &a.game) {
        eprintln!("  the settings could not be put back: {e}"); // the install itself is done: say so and continue
    }
    if !a.keep_temps {
        let _ = fs::remove_dir_all(&saved);
        let _ = fs::remove_file(&a.zip);
    }

    println!("\n  Updated to {}.{}", a.tag, if a.no_restart { " (restart skipped)" } else { " Starting the game ..." });
    if !a.no_restart {
        if let Err(e) = restart_game(&a.game) {
            eprintln!("  {e} — start the game by hand.");
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The five steps over a fake game root.
    #[test]
    fn the_five_steps_keep_what_the_release_does_not_ship() {
        let tmp = std::env::temp_dir().join(format!("cvr-updater-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let game = tmp.join("game");
        fs::create_dir_all(game.join("bin/x64").join("x")).unwrap();
        fs::create_dir_all(game.join("cyberpunkvrport/config/input")).unwrap();
        fs::create_dir_all(game.join("cyberpunkvrport/lua/m")).unwrap();
        fs::write(game.join("bin/x64/Cyberpunk2077.exe"), "").unwrap();
        fs::write(game.join("cyberpunkvrport/config/vrport.ini"), "mine\r\n").unwrap();
        fs::write(game.join("cyberpunkvrport/config/UserSettings.json"), "OLD\r\n").unwrap();
        fs::write(game.join("cyberpunkvrport/config/input/bind.cfg"), "calib\r\n").unwrap();
        fs::write(game.join("cyberpunkvrport/lua/m/save.cfg"), "lua\r\n").unwrap();
        // a release zip: built with the same zip crate the updater reads
        let zip = tmp.join("CyberpunkVRPort-9.9.9.zip");
        {
            let mut w = zip::ZipWriter::new(fs::File::create(&zip).unwrap());
            let opt = zip::write::SimpleFileOptions::default();
            w.add_directory("cyberpunkvrport", opt).unwrap();
            w.start_file("cyberpunkvrport/cyberpunkvrport.dll", opt).unwrap();
            w.write_all(b"NEW-DLL").unwrap();
            w.start_file("cyberpunkvrport/config/UserSettings.json", opt).unwrap();
            w.write_all(b"NEW-USER").unwrap();
            w.start_file("bin/x64/XINPUT9_1_0.dll", opt).unwrap();
            w.write_all(b"NEW-X").unwrap();
            w.finish().unwrap();
        }
        keep_settings(&game, &tmp.join("settings")).unwrap();
        remove_installed(&game).unwrap();
        unpack(&zip, &game).unwrap();
        put_settings_back(&tmp.join("settings"), &game).unwrap();
        // the release's files won, the player's own files came back, the release's UserSettings was NOT overwritten
        assert_eq!(fs::read_to_string(game.join("cyberpunkvrport/cyberpunkvrport.dll")).unwrap(), "NEW-DLL");
        assert_eq!(fs::read_to_string(game.join("bin/x64/XINPUT9_1_0.dll")).unwrap(), "NEW-X");
        assert_eq!(fs::read_to_string(game.join("cyberpunkvrport/config/vrport.ini")).unwrap(), "mine\r\n");
        assert_eq!(fs::read_to_string(game.join("cyberpunkvrport/config/UserSettings.json")).unwrap(), "NEW-USER");
        assert_eq!(fs::read_to_string(game.join("cyberpunkvrport/lua/m/save.cfg")).unwrap(), "lua\r\n");
        // config subfolders are NOT put back — the batch restores the top level only, so a stale tweak tree stays out
        assert!(!game.join("cyberpunkvrport/config/input").exists());
        let _ = fs::remove_dir_all(&tmp);
    }
}
