//! THE GAME'S WINDOW AS AN ORDINARY WINDOW: the launcher's MONITOR OUTPUT "... (Windowed)" choices (monitor_output 3, 4
//! and 5 in vrport-launcher.ini: the game's output, the left eye, the right eye). The others keep the window the port
//! fits to its monitor (cvr-gpu desktop_mirror.rs).
//!
//! The game draws into a virtual client of the render's size (GetClientRect is hooked, cvr-rig os_input.rs), and the
//! desktop shows the centre crop of it at whatever shape the real window has (the desktop mirror), with the cursor
//! mapped through the same crop. So nothing needs the window at any one size, and in this mode the port stops placing
//! it: the game starts in its own Windowed mode (cvr-ffi first_launch.rs), the window gets a resizable frame, the
//! player moves, resizes and maximises it, and its placement is remembered (desktop_window_rect, desktop_maximized).
//! Alt+Enter switches it to borderless fullscreen on its monitor and back (desktop_fullscreen, remembered too). The
//! game's own requests to move or size it are dropped, and the cursor is not confined to it except in fullscreen.
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, Ordering};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromRect, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, GetWindowLongPtrW, GetWindowPlacement, KillTimer, PostMessageW, RegisterWindowMessageW, SetTimer,
    SetWindowLongPtrW, SetWindowPlacement, SetWindowPos, GWL_EXSTYLE, GWL_STYLE, HWND_TOP, SIZE_MINIMIZED, SWP_FRAMECHANGED,
    SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWMAXIMIZED, SW_SHOWNORMAL, WINDOWPLACEMENT, WM_MOVE,
    WM_SIZE, WM_SYSCHAR, WM_SYSKEYDOWN, WM_TIMER, WS_MAXIMIZE, WS_OVERLAPPEDWINDOW, WS_POPUP,
};

use crate::launcher;

/// The free window's remembered state (vrport-launcher.ini), loaded and saved with the launcher's other values:
/// its restored (not maximised) rectangle as x, y, width, height in workspace coordinates -- all zero until it is first
/// placed -- whether it was maximised, and whether it was in borderless fullscreen.
pub static RECT_SAVED: [AtomicI32; 4] = [AtomicI32::new(0), AtomicI32::new(0), AtomicI32::new(0), AtomicI32::new(0)];
pub static MAXIMIZED: AtomicI32 = AtomicI32::new(0);
pub static FULLSCREEN_SAVED: AtomicI32 = AtomicI32::new(0);

/// WM_TIMER id of the debounced save, and its delay.
const SAVE_TIMER: usize = 0xC7D1;
const SAVE_DELAY_MS: u32 = 500;

/// The window a setup was asked for (present path).
static POSTED: AtomicIsize = AtomicIsize::new(0);
/// The window set up (its own thread from here on).
static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// Borderless fullscreen now; also read by the cursor clip, on the present path.
static FULLSCREEN: AtomicBool = AtomicBool::new(false);
/// The render's size, from the present path: the first placement's aspect.
static RENDER_SIZE: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
/// The framed window's placement and style, kept while fullscreen (the window's thread only).
static WINDOWED: Mutex<Option<(WINDOWPLACEMENT, isize)>> = Mutex::new(None);

fn log(text: &str) {
    cvr_host::log::write(text);
}

/// The launcher chose one of the "(Windowed)" outputs.
pub fn free() -> bool {
    launcher::monitor_output_windowed(launcher::MONITOR_OUTPUT.load(Ordering::Relaxed))
}

/// The free window, not fullscreen: the cursor is never confined to it -- neither by the port's capture nor by the
/// game's own ClipCursor -- so its frame can be grabbed and other windows reached. Fullscreen confines it as the
/// fitted window does.
pub fn releases_cursor() -> bool {
    free() && !FULLSCREEN.load(Ordering::Relaxed)
}

fn setup_message() -> u32 {
    static MSG: AtomicU32 = AtomicU32::new(0);
    let m = MSG.load(Ordering::Relaxed);
    if m != 0 {
        return m;
    }
    let name: Vec<u16> = "CyberpunkVRPort.DesktopWindow.Setup".encode_utf16().chain(Some(0)).collect();
    // SAFETY: a NUL-terminated name.
    let m = unsafe { RegisterWindowMessageW(name.as_ptr()) };
    MSG.store(m, Ordering::Relaxed);
    m
}

/// From the present path, with the swapchain's window and the render's size: the first time a window is seen, asks its
/// own thread to set it up (frame, remembered placement, fullscreen) -- a posted message, so no window call crosses
/// threads.
pub fn on_present(hwnd: HWND, render_width: u32, render_height: u32) {
    if hwnd.is_null() || !free() {
        return;
    }
    RENDER_SIZE[0].store(render_width, Ordering::Relaxed);
    RENDER_SIZE[1].store(render_height, Ordering::Relaxed);
    if POSTED.swap(hwnd as isize, Ordering::AcqRel) == hwnd as isize {
        return;
    }
    // SAFETY: the game's window; the message is ours.
    unsafe { PostMessageW(hwnd, setup_message(), 0, 0) };
}

/// user32's own SetWindowPos, not the import hook (cvr-rig os_input.rs), which drops size and position for this window.
unsafe fn place(hwnd: HWND, after: HWND, r: &RECT, flags: u32) -> bool {
    // SAFETY: the caller's window. The hook patches the game's import table, not this crate's.
    unsafe { SetWindowPos(hwnd, after, r.left, r.top, r.right - r.left, r.bottom - r.top, flags) != 0 }
}

fn monitor_info(monitor: windows_sys::Win32::Graphics::Gdi::HMONITOR) -> Option<MONITORINFO> {
    // SAFETY: a zeroed struct of its stated size.
    let mut mi: MONITORINFO = unsafe { core::mem::zeroed() };
    mi.cbSize = core::mem::size_of::<MONITORINFO>() as u32;
    // SAFETY: a monitor handle or null, and the struct above.
    (!monitor.is_null() && unsafe { GetMonitorInfoW(monitor, &mut mi) } != 0).then_some(mi)
}

/// The framed window's first placement: the whole frame at the render's aspect, in 70% of the monitor's work area,
/// centred.
unsafe fn default_rect(hwnd: HWND) -> Option<RECT> {
    // SAFETY: the caller's window.
    let mi = monitor_info(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) })?;
    let (rw, rh) = (RENDER_SIZE[0].load(Ordering::Relaxed), RENDER_SIZE[1].load(Ordering::Relaxed));
    if rw == 0 || rh == 0 {
        return None;
    }
    let (ww, wh) = ((mi.rcWork.right - mi.rcWork.left) as f64, (mi.rcWork.bottom - mi.rcWork.top) as f64);
    let scale = 0.7 * (ww / rw as f64).min(wh / rh as f64);
    let width = ((rw as f64 * scale).round() as i32).max(320);
    let height = ((rh as f64 * scale).round() as i32).max(180);
    let mut outer = RECT { left: 0, top: 0, right: width, bottom: height };
    // SAFETY: the caller's window and a local rectangle.
    unsafe {
        AdjustWindowRectEx(&mut outer, GetWindowLongPtrW(hwnd, GWL_STYLE) as u32, 0, GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
    }
    let (ow, oh) = (outer.right - outer.left, outer.bottom - outer.top);
    let left = mi.rcWork.left + (ww as i32 - ow) / 2;
    let top = mi.rcWork.top + (wh as i32 - oh) / 2;
    Some(RECT { left, top, right: left + ow, bottom: top + oh })
}

/// A remembered rectangle worth restoring: of a usable size, and on a monitor that is still there.
fn saved_rect() -> Option<RECT> {
    let r: [i32; 4] = core::array::from_fn(|i| RECT_SAVED[i].load(Ordering::Relaxed));
    let rect = RECT { left: r[0], top: r[1], right: r[0] + r[2], bottom: r[1] + r[3] };
    // SAFETY: a local rectangle.
    (r[2] >= 200 && r[3] >= 150 && !unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONULL) }.is_null()).then_some(rect)
}

fn placement(hwnd: HWND) -> Option<WINDOWPLACEMENT> {
    // SAFETY: a zeroed struct of its stated size.
    let mut wp: WINDOWPLACEMENT = unsafe { core::mem::zeroed() };
    wp.length = core::mem::size_of::<WINDOWPLACEMENT>() as u32;
    // SAFETY: the caller's window.
    (unsafe { GetWindowPlacement(hwnd, &mut wp) } != 0).then_some(wp)
}

/// Into vrport-launcher.ini, only when something changed: placement in workspace coordinates (GetWindowPlacement's
/// own, so it round-trips through SetWindowPlacement), maximised or not, fullscreen or not.
fn save(hwnd: HWND) {
    let fullscreen = FULLSCREEN.load(Ordering::Relaxed);
    let wp = if fullscreen {
        WINDOWED.lock().unwrap_or_else(|e| e.into_inner()).map(|(wp, _)| wp)
    } else {
        placement(hwnd)
    };
    let Some(wp) = wp else { return };
    let n = wp.rcNormalPosition;
    let rect = [n.left, n.top, n.right - n.left, n.bottom - n.top];
    let maximized = (wp.showCmd == SW_SHOWMAXIMIZED as u32) as i32;
    let mut changed = MAXIMIZED.swap(maximized, Ordering::Relaxed) != maximized;
    changed |= FULLSCREEN_SAVED.swap(fullscreen as i32, Ordering::Relaxed) != fullscreen as i32;
    for (slot, v) in RECT_SAVED.iter().zip(rect) {
        changed |= slot.swap(v, Ordering::Relaxed) != v;
    }
    if changed {
        launcher::cvr_launcher_save(0, 0);
    }
}

unsafe fn enter_fullscreen(hwnd: HWND) {
    // SAFETY: the caller's window, on its own thread.
    unsafe {
        let Some(mi) = monitor_info(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)) else { return };
        let Some(wp) = placement(hwnd) else { return };
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        *WINDOWED.lock().unwrap_or_else(|e| e.into_inner()) = Some((wp, style));
        SetWindowLongPtrW(hwnd, GWL_STYLE, (style & !((WS_OVERLAPPEDWINDOW | WS_MAXIMIZE) as isize)) | WS_POPUP as isize);
        FULLSCREEN.store(true, Ordering::Relaxed);
        place(hwnd, HWND_TOP, &mi.rcMonitor, SWP_FRAMECHANGED | SWP_NOOWNERZORDER);
        let m = mi.rcMonitor;
        log(&format!("DesktopWindow: borderless fullscreen on monitor ({},{})-({},{})\n", m.left, m.top, m.right, m.bottom));
    }
}

unsafe fn exit_fullscreen(hwnd: HWND) {
    // SAFETY: the caller's window, on its own thread.
    unsafe {
        let kept = *WINDOWED.lock().unwrap_or_else(|e| e.into_inner());
        let style = kept.map_or_else(|| GetWindowLongPtrW(hwnd, GWL_STYLE), |(_, s)| s);
        SetWindowLongPtrW(hwnd, GWL_STYLE, (style & !((WS_POPUP | WS_MAXIMIZE) as isize)) | WS_OVERLAPPEDWINDOW as isize);
        FULLSCREEN.store(false, Ordering::Relaxed);
        if let Some((wp, _)) = kept {
            SetWindowPlacement(hwnd, &wp);
        }
        place(hwnd, core::ptr::null_mut(), &RECT::default(), SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER);
        log("DesktopWindow: back to the window\n");
    }
}

unsafe fn setup(hwnd: HWND) {
    WINDOW.store(hwnd as isize, Ordering::Relaxed);
    // SAFETY: the game's window, on its own thread (the setup message is handled in its window procedure).
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        SetWindowLongPtrW(hwnd, GWL_STYLE, (style & !(WS_POPUP as isize)) | WS_OVERLAPPEDWINDOW as isize);
        let maximized = MAXIMIZED.load(Ordering::Relaxed) != 0;
        if let (Some(rect), Some(mut wp)) = (saved_rect(), placement(hwnd)) {
            wp.flags = 0;
            wp.rcNormalPosition = rect;
            wp.showCmd = if maximized { SW_SHOWMAXIMIZED } else { SW_SHOWNORMAL } as u32;
            SetWindowPlacement(hwnd, &wp);
            place(hwnd, core::ptr::null_mut(), &RECT::default(), SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER);
            log(&format!(
                "DesktopWindow: free window, restored at ({},{}) {}x{}{}\n",
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                if maximized { ", maximised" } else { "" }
            ));
        } else if let Some(rect) = default_rect(hwnd) {
            place(hwnd, core::ptr::null_mut(), &rect, SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOOWNERZORDER);
            log(&format!(
                "DesktopWindow: free window, placed at ({},{}) {}x{}\n",
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top
            ));
        }
        if FULLSCREEN_SAVED.load(Ordering::Relaxed) != 0 {
            enter_fullscreen(hwnd);
        }
    }
}

/// From the game window's procedure (cvr-render imgui_overlay.rs), before anything else: Some(result) when the
/// message was handled here and must go no further.
///
/// # Safety
/// Called on the window's own thread, from its window procedure.
pub unsafe fn on_message(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    if !free() {
        return None;
    }
    // SAFETY: the window's own thread (the caller's contract).
    unsafe {
        if msg == setup_message() {
            setup(hwnd);
            return Some(0);
        }
        if WINDOW.load(Ordering::Relaxed) != hwnd as isize {
            return None;
        }
        match msg {
            // Alt+Enter (bit 29: Alt held; bit 30: auto-repeat, ignored), before DXGI or the game can make anything of it.
            WM_SYSKEYDOWN if wparam == VK_RETURN as usize && lparam & (1 << 29) != 0 && lparam & (1 << 30) == 0 => {
                if FULLSCREEN.load(Ordering::Relaxed) {
                    exit_fullscreen(hwnd);
                } else {
                    enter_fullscreen(hwnd);
                }
                save(hwnd);
                Some(0)
            }
            // The Alt+Enter character, which DefWindowProc would answer with a beep.
            WM_SYSCHAR if wparam == VK_RETURN as usize => Some(0),
            // Saved half a second after the last of them: a drag through the window manager is a stream of these,
            // with no WM_EXITSIZEMOVE under Wine.
            WM_SIZE | WM_MOVE => {
                if !(msg == WM_SIZE && wparam == SIZE_MINIMIZED as usize) {
                    SetTimer(hwnd, SAVE_TIMER, SAVE_DELAY_MS, None);
                }
                None
            }
            WM_TIMER if wparam == SAVE_TIMER => {
                KillTimer(hwnd, SAVE_TIMER);
                save(hwnd);
                Some(0)
            }
            _ => None,
        }
    }
}
