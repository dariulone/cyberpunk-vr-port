//! OnFootMoveXY (formerly src/Hooks/OnFootMoveXY.cpp): the on-foot planar movement input, after the game stores its Y
//! scalar, so locomotion follows the chosen source (HMD, either hand) rather than the game heading, and stays off
//! Cyberpunk's `strafeYaw = ±180°` branch cut in `player_locomotion.animgraph`. "Game" (source 0) means forward in the
//! character's own frame, which the native solver already uses.
use super::body_heading::cvr_body_heading_offset;
use cvr_body::cmath::{cos, hypot, max, sin, sqrt};
use cvr_engine::code::find_pattern;
use cvr_engine::trampoline::{allocate, patch_jump, Code};
use core::ffi::c_void;
use std::sync::atomic::{AtomicI8, Ordering};

extern "C" {
    // src/Hooks/HookServices.cpp
    fn cvr_cpp_telemetry_move_xy(move_struct: *mut c_void);
    fn cvr_cpp_swimming_bind_native_input(move_struct: *mut c_void);
    fn cvr_cpp_swimming_active() -> bool;
    fn cvr_cpp_ladder_active() -> bool;
    fn cvr_cpp_menu_mode() -> i32;
    fn cvr_xr_hmd_yaw_rel_to_body() -> f32;
    fn cvr_xr_hand_yaw_rel_to_body(side: i32) -> f32;
}

/// 2.51 (0x36A01F0): movss [rdi+94h],xmm0 / movaps xmm0,xmm0 / movss xmm4,[rdi+90h]
const PATTERN: &[u8] = b"\xF3\x0F\x11\x87\x94\x00\x00\x00\x0F\x28\xC0\xF3\x0F\x10\xA7\x90\x00\x00\x00";
const MASK: &[u8] = b"xxxxxxxxxxxxxxxxxxx";
const REPLACE: usize = 8;

/// Remembered side (`-1` or `+1`, `0` = unlatched) across the `±180°` rear locomotion seam so straight-backward starts
/// and tiny thumb wavering across `x == 0` never oscillate `playerLocomotion.strafeYaw` between `-180°` and `+180°`.
static REAR_SEAM_SIDE: AtomicI8 = AtomicI8::new(0);

/// Keep character-local backward movement `(x, y)` cleanly off Cyberpunk's `strafeYaw = ±180°` discontinuity in
/// `player_locomotion.animgraph` (`Switch` slot `0` vs `4` + `Blend2` left/right start comparator), where `x ≈ 0, y < 0`
/// causes a 1.5–2.5 s leg animation race on start-from-idle. Preserves exact speed `hypot(x, y)`, uses `~1.6°` minimum
/// clearance (`0.028 * |y|`) with `~3.15°` hysteresis (`0.055 * |y|`), and leaves forward / diagonal / strafe untouched.
pub(crate) fn stabilize_rear_move_xy(x: f32, y: f32, side_latch: &mut i8) -> (f32, f32) {
    if !x.is_finite() || !y.is_finite() {
        *side_latch = 0;
        return (x, y);
    }
    let mag = hypot(x, y);
    if mag < 1e-4 || y >= -0.05 {
        *side_latch = 0;
        return (x, y);
    }
    let back = -y;
    let min_x = 0.028 * back;
    let flip_x = 0.055 * back;
    if *side_latch == 0 {
        // Default to `+1` (`+178.4°`), whose `fpp_idle_to_jog_180` -> `fpp_jog_180` phase matches seamlessly with zero snaps.
        *side_latch = if x < -min_x { -1 } else { 1 };
    } else if *side_latch > 0 && x < -flip_x {
        *side_latch = -1;
    } else if *side_latch < 0 && x > flip_x {
        *side_latch = 1;
    }
    if *side_latch > 0 && x < min_x {
        let nx = min_x.min(mag);
        let ny = -sqrt(max(0.0, mag * mag - nx * nx));
        (nx, ny)
    } else if *side_latch < 0 && x > -min_x {
        let nx = (-min_x).max(-mag);
        let ny = -sqrt(max(0.0, mag * mag - nx * nx));
        (nx, ny)
    } else {
        (x, y)
    }
}

#[no_mangle]
pub unsafe extern "C" fn OnOnFootMoveXYCallback(move_struct: *mut c_void) {
    cvr_cpp_telemetry_move_xy(move_struct);
    cvr_cpp_swimming_bind_native_input(move_struct);
    if cvr_cpp_ladder_active() {
        REAR_SEAM_SIDE.store(0, Ordering::Relaxed);
        return; // ladder MoveY is up/down, independent of gaze yaw
    }
    if cvr_cpp_menu_mode() != 0 || move_struct.is_null() {
        REAR_SEAM_SIDE.store(0, Ordering::Relaxed);
        return;
    }
    let p = (move_struct as *mut u8).add(0x90) as *mut f32;
    let (mut x, mut y) = (*p, *p.add(1));
    if x == 0.0 && y == 0.0 {
        REAR_SEAM_SIDE.store(0, Ordering::Relaxed);
        return;
    }
    let src = super::live_reads::movement_source();
    if src > 0 {
        let yaw_opt = match src {
            1 => Some(cvr_xr_hmd_yaw_rel_to_body()),
            2 => Some(cvr_xr_hand_yaw_rel_to_body(0)),
            3 => Some(cvr_xr_hand_yaw_rel_to_body(1)),
            _ => None,
        };
        if let Some(mut yaw) = yaw_opt {
            // A tracking-relative direction into the current native body frame (BodyYawFollowOffset).
            yaw -= cvr_body_heading_offset();
            let (c, s) = (cos(yaw), sin(yaw));
            let rx = x * c - y * s;
            let ry = x * s + y * c;
            x = rx;
            y = ry;
        }
    }
    if !cvr_cpp_swimming_active() {
        let mut side = REAR_SEAM_SIDE.load(Ordering::Relaxed);
        let (sx, sy) = stabilize_rear_move_xy(x, y, &mut side);
        REAR_SEAM_SIDE.store(side, Ordering::Relaxed);
        x = sx;
        y = sy;
    }
    *p = x;
    *p.add(1) = y;
}

/// The original store first (the struct then has the new Y scalar), the callback with rcx = rdi and flags, GPRs and
/// xmm0-5 saved, back past the site.
pub fn stub(at: usize, site: usize, callback: u64) -> Code {
    let mut c = Code::new(at);
    c.bytes(&[0xF3, 0x0F, 0x11, 0x87, 0x94, 0x00, 0x00, 0x00])
        .volatile_call(6, &[0x48, 0x89, 0xF9], callback) // rcx = rdi
        .jmp(site + REPLACE);
    c
}

/// Installed from src/Hooks/OnFootMoveXY.cpp's registration (Boot, 78).
#[no_mangle]
pub unsafe extern "C" fn cvr_hook_on_foot_move_xy_install() -> bool {
    let Some(found) = find_pattern("Cyberpunk2077.exe", PATTERN, MASK) else { return false };
    let Some(tramp) = allocate(found, 256) else { return false };
    stub(tramp, found, OnOnFootMoveXYCallback as *const () as u64).commit();
    patch_jump(found, REPLACE, tramp);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stabilize_rear_move_xy_clears_180_seam_preserves_speed_and_leaves_other_directions_untouched() {
        let mut latch = 0i8;
        // Dead-rear (0, -1) picks +X side (~1.6 deg) with exact unit speed.
        let (x, y) = stabilize_rear_move_xy(0.0, -1.0, &mut latch);
        assert_eq!(latch, 1);
        assert!(x > 0.025 && x < 0.032, "unexpected x={x}");
        assert!((hypot(x, y) - 1.0).abs() < 1e-5);
        assert!(y < -0.999);

        // Small thumb tremor across x = 0 (-0.02 -> +0.01 -> -0.04) stays latched on +1 (never crosses +/-180!).
        for tremor in [-0.02f32, 0.01, -0.04] {
            let (tx, ty) = stabilize_rear_move_xy(tremor, -0.98, &mut latch);
            assert_eq!(latch, 1, "prematurely flipped on tremor {tremor}");
            assert!(tx >= 0.027);
            assert!((hypot(tx, ty) - hypot(tremor, -0.98)).abs() < 1e-5);
        }

        // Deliberate back-left steer (-0.15, -0.95) flips latch to -1 and passes through unmodified!
        let (lx, ly) = stabilize_rear_move_xy(-0.15, -0.95, &mut latch);
        assert_eq!(latch, -1);
        assert_eq!((lx, ly), (-0.15, -0.95));

        // Forward and pure strafe reset latch and pass through bit-for-bit untouched.
        assert_eq!(stabilize_rear_move_xy(0.0, 1.0, &mut latch), (0.0, 1.0));
        assert_eq!(latch, 0);
        assert_eq!(stabilize_rear_move_xy(1.0, 0.0, &mut latch), (1.0, 0.0));
        assert_eq!(latch, 0);
    }
}