//! The XR manager's frame objects (formerly members of the C++ OpenXRManager singleton, handed to the Rust cycle by
//! src/Runtimes/OpenXRFrameLoop.cpp's cvr_cpp_xr_frame_objects): the frame generation's stats overlay and the settings
//! panel. Made on first use in the C++ members' order (the overlay, the panel);
//! left to the process at the DLL's exit (the unload released their D3D12 objects while the device lived; anything left
//! would be released into AMD's freed driver memory), followed by the stereo depth renderer's shutdown that the
//! manager's depth member ran (the singleton's destructor, registered the same way when it was first built).
use core::ffi::c_void;
use std::sync::OnceLock;

unsafe extern "C" {
    fn cvr_xr_framegen_overlay_new() -> *mut c_void;
    fn cvr_vrui_panel_new() -> *mut c_void;
    /// depth_layer.rs: the stereo depth renderer freed.
    fn cvr_xr_depth_shutdown();
    /// The CRT's: runs `callback` at the DLL's exit, after what was registered later.
    fn atexit(callback: extern "C" fn()) -> i32;
}

struct Objects {
    framegen_overlay: usize,
    settings_panel: usize,
}
static OBJECTS: OnceLock<Objects> = OnceLock::new();

fn objects() -> &'static Objects {
    OBJECTS.get_or_init(|| {
        // SAFETY: the constructors' allocations, owned here until the DLL's exit.
        unsafe {
            let framegen_overlay = cvr_xr_framegen_overlay_new() as usize;
            let settings_panel = cvr_vrui_panel_new() as usize;
            atexit(destroy);
            Objects { framegen_overlay, settings_panel }
        }
    })
}

extern "C" fn destroy() {
    // SAFETY: the renderer's own free, once at the DLL's exit.
    unsafe { cvr_xr_depth_shutdown() };
}

/// The frame objects for the cycle (xr_manager_loop.rs) and the shutdown (xr_manager_shutdown.rs).
///
/// # Safety
/// Both pointers are writable.
#[no_mangle]
pub unsafe extern "C" fn cvr_cpp_xr_frame_objects(framegen_overlay: *mut *mut c_void, settings_panel: *mut *mut c_void) {
    let objects = objects();
    // SAFETY: the caller's out-pointers.
    unsafe {
        *framegen_overlay = objects.framegen_overlay as *mut c_void;
        *settings_panel = objects.settings_panel as *mut c_void;
    }
}
