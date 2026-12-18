//! OpenXRManager's Init and Shutdown and the plugin's unload (formerly Runtimes/OpenXRManager.cpp's and Main.cpp's):
//! the manager's init lock is a Rust mutex; Init constructs the manager (its C++ objects, through the frame objects'
//! service) before the runtime's own init; Shutdown stops the runtime, shuts the frame's objects down (the frame
//! generation, the stereo depth, the overlays and panels, the intro, the loading screen, the HUD and its channels)
//! and tears the runtime down, all under that lock.

use core::ffi::c_void;
use core::ptr::null_mut;
use std::sync::Mutex;

/// OpenXRManager::m_initMutex.
static INIT: Mutex<()> = Mutex::new(());

unsafe extern "C" {
    /// Runtimes/OpenXRFrameLoop.cpp: the manager's objects as their Rust handles (OpenXRManager::Get() constructs it).
    fn cvr_cpp_xr_frame_objects(framegen_overlay: *mut *mut c_void, settings_panel: *mut *mut c_void);
    fn cvr_foveated_dlss_shutdown();
    fn cvr_vrs_shutdown();
    fn cvr_xr_remove_simulator_recenter();
    fn cvr_xr_manager_init() -> bool;
    fn cvr_xr_manager_stop();
    fn cvr_xr_manager_teardown();
    fn cvr_framegen_set_depth_capture_enabled(value: bool);
    fn cvr_framegen_presenter_reset();
    fn cvr_xr_depth_poll();
    fn cvr_xr_framegen_overlay_shutdown(overlay: *mut c_void, wait: bool);
    fn cvr_vrui_panel_shutdown(panel: *mut c_void);
    fn cvr_gpu_hw_telemetry_stop();
    fn cvr_intro_overlay_shutdown();
    /// cvr::haptics::Clear (cvr-rig).
    fn cvr_haptics_clear();
    fn cvr_hud_panel_shutdown(channel: u32);
    fn cvr_overlay_set_device_and_queue(device: *mut c_void, queue: *mut c_void);
}

/// The manager's frame objects: the frame generation overlay and the settings panel.
fn frame_objects() -> (*mut c_void, *mut c_void) {
    let (mut overlay, mut panel) = (null_mut(), null_mut());
    // SAFETY: room for each.
    unsafe { cvr_cpp_xr_frame_objects(&mut overlay, &mut panel) };
    (overlay, panel)
}

/// InitOpenXREarly's init (formerly cvr_cpp_xr_init -> OpenXRManager::Init): the manager constructed, then the
/// runtime's init under the init lock.
#[no_mangle]
pub extern "C" fn cvr_cpp_xr_init() {
    let _ = frame_objects();
    let _init = INIT.lock().unwrap_or_else(|p| p.into_inner());
    // SAFETY: the runtime's own init.
    if unsafe { cvr_xr_manager_init() } {
        // The capture is shared; the haptics' tick routes the road's rumble through the chosen actuators.
        crate::vehicle_audio::start();
    }
}

/// OpenXRManager::Shutdown.
fn shutdown() {
    crate::vehicle_audio::stop();
    // SAFETY: the subsystems' own shutdowns, in the C++ order.
    unsafe {
        cvr_haptics_clear();
        cvr_foveated_dlss_shutdown();
        crate::foveated_fsr::shutdown();
        crate::rate_foveation::shutdown();
        cvr_vrs_shutdown();
        cvr_xr_remove_simulator_recenter();
    }
    let _init = INIT.lock().unwrap_or_else(|p| p.into_inner());
    let (overlay, panel) = frame_objects();
    // SAFETY: as above; the objects are the manager's, alive for the process.
    unsafe {
        cvr_xr_manager_stop();
        cvr_framegen_set_depth_capture_enabled(false);
        cvr_framegen_presenter_reset();
        cvr_xr_depth_poll();
        release_depth_renderer();
        cvr_xr_framegen_overlay_shutdown(overlay, true);
        cvr_vrui_panel_shutdown(panel);
        cvr_gpu_hw_telemetry_stop();
        crate::hud_frame::shutdown();
        cvr_intro_overlay_shutdown();
        crate::loading_host::shutdown();
        // The HUD channels: Main, Interaction, Basilisk, Surveillance, HitMarker, VehicleMinimap.
        for channel in 0..6 {
            cvr_hud_panel_shutdown(channel);
        }
        // m_views.clear().
        *(*cvr_xr::views::cvr_xr_views_shared()).count.get() = 0;
        cvr_xr_manager_teardown();
    }
    crate::xr_capture::release_desktop_eye_heap();
}

/// THE STEREO DEPTH RENDERER FREED AT THE UNLOAD, WHILE THE GAME'S D3D12 DEVICE IS STILL ALIVE. It used to be freed only
/// by xr_frame_objects.rs' atexit callback, at the DLL's detach -- after the game had destroyed its device: releasing
/// its pipeline state and root signature then wrote into memory AMD's driver had already freed (amdxc64.dll,
/// EXCEPTION_ACCESS_VIOLATION on a write), and every exit on a Radeon ended in the game's crash reporter (7 of 7 exits on
/// an RX 7900 XTX, 0.2.7). Its in-flight records first: the manager is stopped, so their submit fences only have to
/// pass (bounded wait, the GPU drains in milliseconds); the atexit free then finds nothing left.
fn release_depth_renderer() {
    for _ in 0..250 {
        if crate::depth_layer::cvr_xr_depth_idle() {
            break;
        }
        crate::depth_layer::cvr_xr_depth_poll();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    crate::depth_layer::cvr_xr_depth_shutdown();
}

/// The plugin's unload (formerly Main.cpp's): the overlay drops its device references, then the manager shuts down --
/// while D3D is still alive.
#[no_mangle]
pub extern "C" fn cvr_cpp_shutdown_overlay_and_xr() {
    // SAFETY: the overlay's own reset.
    unsafe { cvr_overlay_set_device_and_queue(null_mut(), null_mut()) };
    shutdown();
}
