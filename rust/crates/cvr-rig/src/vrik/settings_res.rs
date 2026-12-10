//! SettingsRes (formerly src/Hooks/SettingsRes.cpp): the render-settings object as the engine finalises it. Read-only
//! apart from the forced-resolution override the C++ core applies to it: the active and target resolutions are logged
//! with the size the XR runtime recommends, which is a REFERENCE value (printing it beside the others was once misread
//! as evidence of a forced override). Logged on change only.
//!
//! THE PATCH (2.51 sub_1434E13D0 @ 0x34E1609): `mov r8d,[rbx+18h] / mov r9d,[rbx+8Ch]` goes to a stub
//! that saves the flags, the volatile registers and xmm0-xmm3, calls OnSettingsResCallback(rbx) on an aligned stack,
//! restores everything and runs the two loads, then returns to the native compare.
use core::ffi::c_void;
use cvr_engine::code::{find_pattern, read};
use cvr_engine::trampoline::{allocate, patch_jump, Code};
use std::sync::Mutex;

extern "C" {
    /// The settings object to the core (g_settingsResPtr, ApplySettingsResolutionOverride); the previous one back.
    fn cvr_cpp_settings_res_apply(settings: usize) -> usize;
    /// GetForcedRenderWidthValue / GetForcedRenderHeightValue.
    fn cvr_cpp_forced_render_size(width: *mut u32, height: *mut u32);
}

const PATTERN: &[u8] = b"\x44\x8B\x43\x18\x44\x8B\x8B\x8C\x00\x00\x00\x4C\x89\x6C\x24\x70\x45\x3B\xC1";
const MASK: &[u8] = b"xxxxxxxxxxxxxxxxxxx";
const REPLACE: usize = 11;

struct State {
    hits: u64,
    last: [u32; 4],
}
static STATE: Mutex<State> = Mutex::new(State { hits: 0, last: [0; 4] });

#[no_mangle]
pub unsafe extern "C" fn OnSettingsResCallback(settings_ptr: *mut c_void) {
    let mut state = STATE.lock().unwrap_or_else(|p| p.into_inner());
    state.hits += 1;
    let settings = settings_ptr as usize;
    if settings < 0x10000 {
        return;
    }
    let previous = cvr_cpp_settings_res_apply(settings);
    if settings == previous && state.hits % 600 != 1 {
        return;
    }
    let field = |at: usize| read::<u32>(settings + at).unwrap_or(0);
    // active at +0x18/+0x1C, target at +0x8C/+0x90 (2.5: +0xB0/+0xB4, 2.31: +0x84/+0x88)
    let now = [field(0x18), field(0x1C), field(0x8C), field(0x90)];
    let changed = now != state.last;
    state.last = now;
    if changed {
        let (mut forced_w, mut forced_h) = (0u32, 0u32);
        cvr_cpp_forced_render_size(&mut forced_w, &mut forced_h);
        cvr_host::vlog_to!(super::env::log,
            "SettingsRes hook: ptr={settings:016X} active={}x{} target={}x{} forced={forced_w}x{forced_h}\n",
            now[0], now[1], now[2], now[3]
        );
    }
}

/// The stub at `at`, returning to `back` after the relocated loads.
fn stub(at: usize, back: usize, callback: u64) -> Code {
    let mut c = Code::new(at);
    c.volatile_call(4, &[0x48, 0x89, 0xD9], callback) // mov rcx, rbx
        .bytes(&PATTERN[..REPLACE])
        .jmp(back);
    c
}

/// Installed from src/Hooks/SettingsRes.cpp's registration (Boot, 85).
#[no_mangle]
pub unsafe extern "C" fn cvr_hook_settings_res_install() -> bool {
    let Some(found) = find_pattern("Cyberpunk2077.exe", PATTERN, MASK) else {
        return false;
    };
    let Some(tramp) = allocate(found, 512) else { return false };
    let code = stub(tramp, found + REPLACE, OnSettingsResCallback as *const () as u64);
    // SAFETY: fresh arena memory, then a site whose 11 bytes the stub reproduces.
    code.commit();
    patch_jump(found, REPLACE, tramp);
    true
}
