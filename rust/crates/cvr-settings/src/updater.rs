//! THE UPDATE (the launcher's "Check for updates"): when the launcher opens, GitHub is asked for the port's releases;
//! a release published after the installed one is offered in the launcher; on yes its zip is downloaded beside a
//! script (autoupdate.bat) into %TEMP%\CyberpunkVRPort-update, the script is started and the game's process ends --
//! the launcher with it. The script waits for the game to be gone, keeps the player's settings (the plugin's config
//! and lua folders), runs the installed UNINSTALL.bat unattended (/auto), unpacks the new release into the game's root, puts
//! back the settings the release does not ship itself (vrport.ini, vrport-launcher.ini, the calibration ...), and
//! starts the game again -- which opens the launcher.
//!
//! For tests: CVR_UPDATE_AS=<tag> takes the installed version to be that release; CVR_UPDATE_DRY=1 stops after the
//! download (checked, the script written) without starting it or closing the game; CVR_UPDATE_ROOT=<folder> has the
//! script update that copy of a game's root instead of this one.
//!
//! "Newer" is by the releases' publication dates, not their tags (the tags are not ordered as numbers: 0.2.45 came
//! before 0.2.5). Only a build that is itself a published release is offered one: a development build (a tag GitHub
//! does not have) is never asked to replace itself.
//!
//! WinHTTP is loaded when first needed (no import of the plugin on it); every request runs on a thread of its own and
//! tells the launcher through a posted message.
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::{CloseHandle, HWND};
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, GetCurrentProcess, GetCurrentProcessId, TerminateProcess, CREATE_NEW_CONSOLE, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use cvr_host::log;

/// The repository whose releases are the port's.
const REPO: &str = "dariulone/cyberpunk-vr-port";
const AGENT: &str = "CyberpunkVRPort-updater";
/// Posted to the launcher whenever the state changes.
pub const WM_UPDATE: u32 = WM_APP + 41;
const SCRIPT: &str = include_str!("templates/autoupdate.bat");

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Idle,
    Checking,
    UpToDate,
    Available { tag: String, url: String, size: u64 },
    Downloading { tag: String, got: u64, size: u64 },
    /// The script is running; the game's process ends next.
    Installing { tag: String },
    Failed(String),
}

static STATE: Mutex<State> = Mutex::new(State::Idle);
static NOTIFY: AtomicIsize = AtomicIsize::new(0);
static CANCEL: AtomicBool = AtomicBool::new(false);
static CHECKED: AtomicBool = AtomicBool::new(false);

pub fn state() -> State {
    STATE.lock().unwrap_or_else(|p| p.into_inner()).clone()
}
fn set(s: State) {
    *STATE.lock().unwrap_or_else(|p| p.into_inner()) = s;
    let hwnd = NOTIFY.load(Ordering::Acquire);
    if hwnd != 0 {
        // SAFETY: a window handle the launcher registered; posting to a gone window only fails.
        unsafe { PostMessageW(hwnd as HWND, WM_UPDATE, 0, 0) };
    }
}

// ---- the releases ------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub tag: String,
    /// ISO 8601 (UTC, "Z"): ordered as text.
    pub published: String,
    pub url: String,
    pub size: u64,
}

fn text_of(v: &crate::json::Value) -> String {
    v.as_string().map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
}

/// The published releases (neither drafts nor pre-releases) that carry the port's zip, from GitHub's list.
pub fn releases(json: &[u8]) -> Result<Vec<Release>, String> {
    let root = crate::json::parse(json)?;
    if !root.is_array() {
        return Err("the release list is not a list".into());
    }
    let mut out = Vec::new();
    for i in 0..root.size() {
        let r = root.at(i);
        if r.get(b"draft").as_bool().unwrap_or(true) || r.get(b"prerelease").as_bool().unwrap_or(true) {
            continue;
        }
        let tag = text_of(r.get(b"tag_name"));
        let published = text_of(r.get(b"published_at"));
        if tag.is_empty() || published.is_empty() {
            continue;
        }
        let assets = r.get(b"assets");
        let wanted = format!("CyberpunkVRPort-{tag}.zip");
        let mut pick: Option<(String, u64)> = None;
        for k in 0..assets.size() {
            let a = assets.at(k);
            let name = text_of(a.get(b"name"));
            let url = text_of(a.get(b"browser_download_url"));
            let size = a.get(b"size").as_double().map_or(0, |v| v.max(0.0) as u64);
            if url.is_empty() {
                continue;
            }
            if name == wanted {
                pick = Some((url, size));
                break;
            }
            let lower = name.to_ascii_lowercase();
            if pick.is_none() && lower.starts_with("cyberpunkvrport-") && lower.ends_with(".zip") && !lower.contains("symbols") {
                pick = Some((url, size));
            }
        }
        if let Some((url, size)) = pick {
            out.push(Release { tag, published, url, size });
        }
    }
    Ok(out)
}

/// The release to offer over `current`: the latest published one, when `current` is itself a published release that
/// came out before it.
pub fn newer(list: &[Release], current: &str) -> Option<Release> {
    let latest = list.iter().max_by(|a, b| a.published.cmp(&b.published))?;
    if latest.tag == current {
        return None;
    }
    let installed = list.iter().find(|r| r.tag == current)?;
    (installed.published < latest.published).then(|| latest.clone())
}

/// A tag safe in a file name and a command line.
fn plain(tag: &str) -> bool {
    !tag.is_empty() && tag.len() <= 40 && tag.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-' || c == b'_')
}

// ---- WinHTTP, loaded on first use ----------------------------------------------------------------------------------

type H = *mut c_void;
struct Http {
    open: unsafe extern "system" fn(*const u16, u32, *const u16, *const u16, u32) -> H,
    connect: unsafe extern "system" fn(H, *const u16, u16, u32) -> H,
    request: unsafe extern "system" fn(H, *const u16, *const u16, *const u16, *const u16, *const *const u16, u32) -> H,
    send: unsafe extern "system" fn(H, *const u16, u32, *const c_void, u32, u32, usize) -> i32,
    receive: unsafe extern "system" fn(H, *mut c_void) -> i32,
    query: unsafe extern "system" fn(H, u32, *const u16, *mut c_void, *mut u32, *mut u32) -> i32,
    read: unsafe extern "system" fn(H, *mut c_void, u32, *mut u32) -> i32,
    timeouts: unsafe extern "system" fn(H, i32, i32, i32, i32) -> i32,
    close: unsafe extern "system" fn(H) -> i32,
}
// SAFETY: plain function pointers.
unsafe impl Sync for Http {}
unsafe impl Send for Http {}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn http() -> Option<&'static Http> {
    static HTTP: OnceLock<Option<Http>> = OnceLock::new();
    HTTP.get_or_init(|| {
        // SAFETY: winhttp.dll from System32 and its documented exports, each cast to its own signature.
        unsafe {
            let m = LoadLibraryW(wide("winhttp.dll").as_ptr());
            if m.is_null() {
                return None;
            }
            macro_rules! f {
                ($name:literal) => {
                    core::mem::transmute(GetProcAddress(m, concat!($name, "\0").as_ptr())?)
                };
            }
            Some(Http {
                open: f!("WinHttpOpen"),
                connect: f!("WinHttpConnect"),
                request: f!("WinHttpOpenRequest"),
                send: f!("WinHttpSendRequest"),
                receive: f!("WinHttpReceiveResponse"),
                query: f!("WinHttpQueryHeaders"),
                read: f!("WinHttpReadData"),
                timeouts: f!("WinHttpSetTimeouts"),
                close: f!("WinHttpCloseHandle"),
            })
        }
    })
    .as_ref()
}

/// Closes its WinHTTP handles in reverse.
struct Handles<'a>(&'a Http, Vec<H>);
impl Drop for Handles<'_> {
    fn drop(&mut self) {
        for h in self.1.iter().rev() {
            if !h.is_null() {
                // SAFETY: a handle this request opened.
                unsafe { (self.0.close)(*h) };
            }
        }
    }
}

const ACCESS_AUTOMATIC_PROXY: u32 = 4;
const ACCESS_DEFAULT_PROXY: u32 = 0;
const FLAG_SECURE: u32 = 0x0080_0000;
const QUERY_STATUS_CODE: u32 = 19;
const QUERY_CONTENT_LENGTH: u32 = 5;
const QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

/// A GET of an https URL (redirects followed), its body handed to `sink` in pieces with the length the response
/// announced (0 when it did not). Err with the reason.
fn get(url: &str, accept: &str, mut sink: impl FnMut(&[u8], u64) -> Result<(), String>) -> Result<(), String> {
    let http = http().ok_or("WinHTTP is unavailable")?;
    let rest = url.strip_prefix("https://").ok_or("not an https address")?;
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let path = if path.is_empty() { "/" } else { path };
    // SAFETY: WinHTTP's documented calls with handles this function owns (closed by Handles).
    unsafe {
        let agent = wide(AGENT);
        let mut session = (http.open)(agent.as_ptr(), ACCESS_AUTOMATIC_PROXY, core::ptr::null(), core::ptr::null(), 0);
        if session.is_null() {
            session = (http.open)(agent.as_ptr(), ACCESS_DEFAULT_PROXY, core::ptr::null(), core::ptr::null(), 0);
        }
        if session.is_null() {
            return Err("no HTTP session".into());
        }
        let mut handles = Handles(http, vec![session]);
        (http.timeouts)(session, 15000, 15000, 30000, 60000);
        let connect = (http.connect)(session, wide(host).as_ptr(), 443, 0);
        if connect.is_null() {
            return Err(format!("cannot reach {host}"));
        }
        handles.1.push(connect);
        let request = (http.request)(connect, wide("GET").as_ptr(), wide(path).as_ptr(), core::ptr::null(), core::ptr::null(), core::ptr::null(), FLAG_SECURE);
        if request.is_null() {
            return Err("cannot open the request".into());
        }
        handles.1.push(request);
        let headers = wide(&format!("Accept: {accept}\r\n"));
        if (http.send)(request, headers.as_ptr(), u32::MAX, core::ptr::null(), 0, 0, 0) == 0 || (http.receive)(request, core::ptr::null_mut()) == 0 {
            return Err(format!("no answer from {host}"));
        }
        let number = |info: u32| -> u32 {
            let (mut v, mut len) = (0u32, 4u32);
            if (http.query)(request, info | QUERY_FLAG_NUMBER, core::ptr::null(), (&raw mut v).cast(), &mut len, core::ptr::null_mut()) == 0 {
                0
            } else {
                v
            }
        };
        let status = number(QUERY_STATUS_CODE);
        if status != 200 {
            return Err(format!("{host} answered {status}"));
        }
        let length = u64::from(number(QUERY_CONTENT_LENGTH));
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let mut got = 0u32;
            if (http.read)(request, buffer.as_mut_ptr().cast(), buffer.len() as u32, &mut got) == 0 {
                return Err("the download broke off".into());
            }
            if got == 0 {
                return Ok(());
            }
            sink(&buffer[..got as usize], length)?;
        }
    }
}

// ---- the check ----------------------------------------------------------------------------------------------------

/// Asks GitHub once per launch (on a thread); `hwnd` hears every change of state.
pub fn start_check(hwnd: HWND) {
    attach(hwnd);
    if CHECKED.swap(true, Ordering::AcqRel) {
        return;
    }
    set(State::Checking);
    let _ = std::thread::Builder::new().name("cvr update check".into()).spawn(|| {
        // CVR_UPDATE_AS (tests): the installed version taken to be another release
        let pretend = std::env::var("CVR_UPDATE_AS").ok().filter(|v| plain(v));
        let current = pretend.as_deref().unwrap_or(cvr_host::RELEASE);
        let mut body = Vec::new();
        let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=40");
        let result = get(&url, "application/vnd.github+json", |piece, _| {
            body.extend_from_slice(piece);
            if body.len() > 8 << 20 { Err("the release list is too long".into()) } else { Ok(()) }
        })
        .and_then(|()| releases(&body));
        match result {
            Ok(list) => match newer(&list, current) {
                Some(r) if plain(&r.tag) => {
                    log!("[update] {} is out (installed {current}): {}\n", r.tag, r.url);
                    set(State::Available { tag: r.tag, url: r.url, size: r.size });
                }
                _ => {
                    let known = list.iter().any(|r| r.tag == current);
                    log!("[update] up to date ({current}{})\n", if known { "" } else { ", not a published release" });
                    set(State::UpToDate);
                }
            },
            Err(e) => {
                log!("[update] the check failed: {e}\n");
                set(State::Failed(e));
            }
        }
    });
}

/// The launcher's window hears the changes from now on (0: no more).
pub fn attach(hwnd: HWND) {
    NOTIFY.store(hwnd as isize, Ordering::Release);
}

/// "Later": the offer put away for this launch.
pub fn dismiss() {
    if matches!(state(), State::Available { .. } | State::Failed(_)) {
        set(State::Idle);
    }
}

/// The launcher is going: no more messages to it, and a download under way is abandoned.
pub fn detach() {
    NOTIFY.store(0, Ordering::Release);
    CANCEL.store(true, Ordering::Release);
}

// ---- the install --------------------------------------------------------------------------------------------------

/// %TEMP%\CyberpunkVRPort-update.
fn work_dir() -> PathBuf {
    std::env::temp_dir().join("CyberpunkVRPort-update")
}

/// The game's executable and its root (the folder above bin\x64).
fn game_paths() -> Option<(PathBuf, PathBuf)> {
    let mut buffer = vec![0u16; 32768];
    // SAFETY: this process's own module name into a buffer of its length.
    let n = unsafe { GetModuleFileNameW(core::ptr::null_mut(), buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if n == 0 || n >= buffer.len() {
        return None;
    }
    let exe = PathBuf::from(String::from_utf16_lossy(&buffer[..n]));
    let root = exe.parent()?.parent()?.parent()?.to_path_buf();
    root.join("bin").join("x64").join("Cyberpunk2077.exe").exists().then_some((exe, root))
}

/// "Install": the offered release downloaded (its progress told), then the script started and the game's process ended.
pub fn start_install() {
    let State::Available { tag, url, size } = state() else { return };
    CANCEL.store(false, Ordering::Release);
    set(State::Downloading { tag: tag.clone(), got: 0, size });
    let _ = std::thread::Builder::new().name("cvr update download".into()).spawn(move || {
        match download_and_run(&tag, &url, size) {
            Ok(()) => {
                set(State::Installing { tag: tag.clone() });
                log!("[update] {tag}: the script runs; the game closes\n");
                cvr_host::log::flush();
                // The launcher is the only window yet; the script waits for this process to be gone.
                std::thread::sleep(std::time::Duration::from_millis(700));
                // SAFETY: ending this very process.
                unsafe { TerminateProcess(GetCurrentProcess(), 0) };
            }
            Err(e) if CANCEL.load(Ordering::Acquire) => {
                log!("[update] {tag}: abandoned ({e})\n");
                set(State::Idle);
            }
            Err(e) => {
                log!("[update] {tag}: {e}\n");
                set(State::Failed(e));
            }
        }
    });
}

fn download_and_run(tag: &str, url: &str, size: u64) -> Result<(), String> {
    let (_, mut root) = game_paths().ok_or("the game's folder was not found")?;
    // CVR_UPDATE_ROOT (tests): the script updates that folder (a copy of a game's root) instead of this game's
    if let Some(test) = std::env::var_os("CVR_UPDATE_ROOT").map(PathBuf::from).filter(|r| r.join("bin").join("x64").join("Cyberpunk2077.exe").exists()) {
        root = test;
    }
    let dir = work_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
    let zip = dir.join(format!("CyberpunkVRPort-{tag}.zip"));
    let part = dir.join(format!("CyberpunkVRPort-{tag}.zip.part"));
    let mut file = std::fs::File::create(&part).map_err(|e| format!("cannot write {}: {e}", part.display()))?;
    let mut got = 0u64;
    let mut told = std::time::Instant::now();
    let result = get(url, "application/octet-stream", |piece, length| {
        if CANCEL.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        file.write_all(piece).map_err(|e| format!("cannot write the download: {e}"))?;
        got += piece.len() as u64;
        if told.elapsed().as_millis() >= 100 {
            told = std::time::Instant::now();
            set(State::Downloading { tag: tag.to_string(), got, size: if length > 0 { length } else { size } });
        }
        Ok(())
    });
    drop(file);
    if let Err(e) = result {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    if size > 0 && got != size {
        let _ = std::fs::remove_file(&part);
        return Err(format!("the download is {got} bytes, the release says {size}"));
    }
    let head = std::fs::read(&part).map(|b| b.get(..2) == Some(b"PK")).unwrap_or(false);
    if !head {
        let _ = std::fs::remove_file(&part);
        return Err("the download is not a zip".into());
    }
    let _ = std::fs::remove_file(&zip);
    std::fs::rename(&part, &zip).map_err(|e| format!("cannot keep the download: {e}"))?;
    set(State::Downloading { tag: tag.to_string(), got, size: got });
    // under Wine the script has no tool to unpack with: done here, and it copies the folder's content into the game
    if cvr_engine::code::running_under_wine() {
        let unpacked = dir.join("unpacked");
        let _ = std::fs::remove_dir_all(&unpacked);
        std::fs::File::open(&zip)
            .map_err(zip::result::ZipError::from)
            .and_then(|file| zip::ZipArchive::new(file)?.extract(&unpacked))
            .map_err(|e| format!("cannot unpack {}: {e}", zip.display()))?;
    }
    // the script, with Windows line ends (cmd reads a batch file by byte offsets: LF alone breaks its labels)
    let script = dir.join("autoupdate.bat");
    let text = SCRIPT.replace("\r\n", "\n").replace('\n', "\r\n");
    std::fs::write(&script, text).map_err(|e| format!("cannot write {}: {e}", script.display()))?;
    // CVR_UPDATE_DRY (tests): downloaded and checked, the script written -- and neither started nor the game closed
    if std::env::var_os("CVR_UPDATE_DRY").is_some() {
        log!("[update] {tag}: test run -- {got} bytes in {}, {} written, nothing started\n", zip.display(), script.display());
        return Err(format!("Test run: {tag} downloaded ({:.1} MB) and checked; not installed.", got as f64 / 1048576.0));
    }
    // phase 2 runs as the batch (the default) or, when vrport-launcher.ini asks for it and the release
    // ships the binary, as cvr-updater.exe
    let helper = root.join("cyberpunkvrport").join("cvr-updater.exe");
    let want_helper = crate::launcher::UPDATER_EXE.load(Ordering::Relaxed) != 0;
    let line = if want_helper && helper.exists() {
        format!(
            "\"{}\" --parent {} --game \"{}\" --zip \"{}\" --tag \"{tag}\"",
            helper.display(),
            // SAFETY: GetCurrentProcessId has no preconditions; the pid is only passed to our helper to wait on.
            unsafe { GetCurrentProcessId() },
            root.display(),
            zip.display()
        )
    } else {
        if want_helper {
            log!("[update] {tag}: updater_exe is set but {} is missing, using the batch\n", helper.display());
        }
        let cmd = std::env::var("SystemRoot").map(|r| format!("{r}\\System32\\cmd.exe")).unwrap_or_else(|_| "cmd.exe".into());
        format!("\"{cmd}\" /c \"\"{}\" \"{}\" \"{tag}\"\"", script.display(), root.display())
    };
    log!("[update] {tag}: downloaded {got} bytes to {}; starting {line}\n", zip.display());
    let mut line_w = wide(&line);
    // SAFETY: CreateProcessW with a writable command line and zeroed start-up structures.
    unsafe {
        let mut si: STARTUPINFOW = core::mem::zeroed();
        si.cb = size_of::<STARTUPINFOW>() as u32;
        let mut pi: PROCESS_INFORMATION = core::mem::zeroed();
        let dir_w = wide(&dir.display().to_string());
        if CreateProcessW(core::ptr::null(), line_w.as_mut_ptr(), core::ptr::null(), core::ptr::null(), 0, CREATE_NEW_CONSOLE, core::ptr::null(), dir_w.as_ptr(), &si, &mut pi) == 0 {
            return Err("the update script did not start".into());
        }
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"[
      {"tag_name":"0.2.7","draft":false,"prerelease":false,"published_at":"2026-12-02T10:00:00Z",
       "assets":[{"name":"CyberpunkVRPort-0.2.7-symbols.zip","size":5,"browser_download_url":"https://x/s.zip"},
                 {"name":"CyberpunkVRPort-0.2.7.zip","size":100,"browser_download_url":"https://x/0.2.7.zip"}]},
      {"tag_name":"0.2.8-rc","draft":false,"prerelease":true,"published_at":"2026-12-03T10:00:00Z",
       "assets":[{"name":"CyberpunkVRPort-0.2.8-rc.zip","size":1,"browser_download_url":"https://x/rc.zip"}]},
      {"tag_name":"0.2.6","draft":false,"prerelease":false,"published_at":"2026-11-29T10:00:00Z",
       "assets":[{"name":"CyberpunkVRPort-0.2.6.zip","size":90,"browser_download_url":"https://x/0.2.6.zip"}]},
      {"tag_name":"0.2.45","draft":false,"prerelease":false,"published_at":"2026-11-01T10:00:00Z",
       "assets":[{"name":"CyberpunkVRPort-0.2.45.zip","size":80,"browser_download_url":"https://x/0.2.45.zip"}]}
    ]"#;

    #[test]
    fn the_latest_published_release_is_offered_by_date() {
        let list = releases(LIST.as_bytes()).unwrap();
        // the pre-release is not one; the symbols zip is not the package
        assert_eq!(list.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(), ["0.2.7", "0.2.6", "0.2.45"]);
        assert_eq!(list[0].url, "https://x/0.2.7.zip");
        assert_eq!(list[0].size, 100);
        let offer = newer(&list, "0.2.6").unwrap();
        assert_eq!(offer.tag, "0.2.7");
        // 0.2.45 is older than 0.2.6 although it reads as a larger number
        assert_eq!(newer(&list, "0.2.45").unwrap().tag, "0.2.7");
        // the latest itself, and a development build GitHub does not know, are left alone
        assert!(newer(&list, "0.2.7").is_none());
        assert!(newer(&list, "0.2.99-local").is_none());
        assert!(newer(&[], "0.2.6").is_none());
    }

    #[test]
    fn a_tag_is_used_only_when_plain() {
        assert!(plain("0.2.7"));
        assert!(plain("0.2.5.9"));
        assert!(!plain("0.2.7 & del"));
        assert!(!plain(""));
        assert!(!plain("..\\x"));
    }
}
