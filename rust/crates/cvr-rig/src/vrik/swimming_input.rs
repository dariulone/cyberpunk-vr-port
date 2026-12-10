//! Swimming by the arms (formerly src/Hooks/SwimmingInput.cpp): the player's swim state the scripts publish, both
//! hands' strokes turned into the native locomotion actions (MoveY, ToggleSprint, Jump, Dive) at the game's shared
//! CName action reader -- only this player's four reads, never a table entry or an input event -- and the heading the
//! roomscale move steers the stroke by. The reader's leaf contract is kept by the asm thunk
//! (src/Hooks/SwimmingActionLeafThunk.asm, CvrSwimmingActionDetour), which calls CvrSwimmingActionAfter here. The C++
//! API (cvr::swimming::*) forwards here from src/Hooks/WaterLadderRust.cpp.
use super::camera_link::HeadPose;
use super::env::g_isInVehicle;
use super::ladder_input::{cvr_ladder_active, cvr_ladder_mix_move};
use super::roomscale_move::{cvr_roomscale_player_identity, now_us};
use super::xinput::{SwimInput, VrController};
use core::ffi::c_void;
use cvr_body::cmath::{atan2, max};
use cvr_body::swim::{forward_action, hand_in_tracking_space, in_water, presence_fresh, state_fresh, AscendStroke, Breaststroke, Sample, SprintButton};
use cvr_body::xr::{rotate_vector, Quat, Vec3};
use cvr_engine::code::{expect, image_base, read, Pattern};
use cvr_engine::hooks::{install_chain, Detour};
use cvr_engine::trampoline::{allocate, patch_jump, Code};
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};

extern "C" {
    static mut CvrSwimmingActionOriginal: *mut c_void;
    fn CvrSwimmingActionDetour();
    fn cvr_cpp_pose_scene_tier() -> i32;
    fn cvr_cpp_menu_mode() -> i32;
    fn cvr_cpp_device_cam_active() -> bool;
    fn cvr_cpp_braindance_active() -> bool;
    fn cvr_cpp_ui_popup_open() -> i32;
    fn cvr_cpp_overlay_visible() -> bool;
    fn cvr_cpp_swimming_player_input_object(locomotion: *mut c_void) -> usize;
    fn cvr_cpp_swimming_script_hooks_active() -> bool;
}

const FORWARD: i32 = 0;
const BOOST: i32 = 1;
const ASCEND: i32 = 2;
const DIVE: i32 = 3;

const fn hash(text: &[u8]) -> u64 {
    let mut h = 14695981039346656037u64;
    let mut i = 0;
    while i < text.len() {
        h ^= text[i] as u64;
        h = h.wrapping_mul(1099511628211);
        i += 1;
    }
    h
}
const MOVE_X: u64 = hash(b"MoveX");
const MOVE_Y: u64 = hash(b"MoveY");
const TOGGLE_SPRINT: u64 = hash(b"ToggleSprint");
const SPRINT: u64 = hash(b"Sprint");
const JUMP: u64 = hash(b"Jump");
const DIVE_NAME: u64 = hash(b"Dive");

struct State {
    player: usize,
    stamp: u64,
    strokes: u64,
    state: i32,
    fast: i32,
    gesture: Breaststroke,
    ascent: AscendStroke,
    sprint: SprintButton,
    input: SwimInput,
    button: bool,
    tracking: bool,
    automatic: bool,
    paused: bool,
    water_context: bool,
    manual: bool,
    manual_sprint: bool,
    direction: Vec3,
    input_stamp: u64,
    ascents: u64,
    input_object: usize,
    input_owner: usize,
    input_owner_stamp: u64,
}
static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| {
    Mutex::new(State {
        player: 0,
        stamp: 0,
        strokes: 0,
        state: -1,
        fast: -1,
        gesture: Breaststroke::default(),
        ascent: AscendStroke::default(),
        sprint: SprintButton::default(),
        input: SwimInput::default(),
        button: false,
        tracking: false,
        automatic: false,
        paused: false,
        water_context: false,
        manual: false,
        manual_sprint: false,
        direction: Vec3::default(),
        input_stamp: 0,
        ascents: 0,
        input_object: 0,
        input_owner: 0,
        input_owner_stamp: 0,
    })
});
fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}
impl State {
    fn fresh(&self, now: u64) -> bool {
        state_fresh(self.player, cvr_roomscale_player_identity(), self.stamp, now, self.state)
    }
    fn present(&self, now: u64) -> bool {
        presence_fresh(self.player, cvr_roomscale_player_identity(), self.stamp, now, self.state, self.water_context)
    }
    fn clear(&mut self) {
        self.gesture.reset();
        self.ascent.reset();
        self.sprint.reset();
        self.input = SwimInput::default();
        self.button = false;
        self.tracking = false;
        self.automatic = false;
        self.manual = false;
        self.manual_sprint = false;
        self.input_stamp = 0;
    }
}
unsafe fn context_allowed() -> bool {
    let tier = cvr_cpp_pose_scene_tier();
    cvr_cpp_menu_mode() == 0
        && !cvr_ladder_active()
        && !g_isInVehicle
        && !cvr_cpp_braindance_active()
        && !cvr_cpp_device_cam_active()
        && cvr_cpp_ui_popup_open() == 0
        && !cvr_cpp_overlay_visible()
        && tier > 0
        && tier < 4
}

#[no_mangle]
pub extern "C" fn cvr_swimming_active() -> bool {
    state().present(now_us())
}
/// The context the native locomotion sampler just used, bound when its provider is GetPlayer()'s.
#[no_mangle]
pub unsafe extern "C" fn cvr_swimming_bind_native_input(locomotion: *mut c_void) {
    if !cvr_swimming_active() && !cvr_ladder_active() {
        return;
    }
    let input = cvr_cpp_swimming_player_input_object(locomotion);
    if input == 0 {
        return;
    }
    let mut s = state();
    s.input_object = input;
    s.input_owner = cvr_roomscale_player_identity();
    s.input_owner_stamp = now_us();
}
#[no_mangle]
pub unsafe extern "C" fn cvr_swimming_native_action(action: i32) -> f32 {
    if !context_allowed() {
        return 0.0;
    }
    let s = state();
    let now = now_us();
    if s.paused || !s.fresh(now) || s.input_stamp == 0 || now < s.input_stamp || now - s.input_stamp > 100000 {
        return 0.0;
    }
    if s.manual && action != ASCEND {
        return 0.0;
    }
    match action {
        FORWARD => forward_action(s.input.forward, s.input.boost, s.fast, s.manual_sprint),
        BOOST => {
            if s.input.boost && s.input.forward > 0.8 {
                1.0
            } else {
                0.0
            }
        }
        ASCEND => {
            if s.input.ascend > 0.1 {
                1.0
            } else {
                0.0
            }
        }
        DIVE => s.input.dive as i32 as f32,
        _ => 0.0,
    }
}
type ActionFn = unsafe extern "system" fn(*mut c_void, u64) -> f32;
unsafe fn original_action(object: *mut c_void, name: u64) -> f32 {
    let f: ActionFn = core::mem::transmute(CvrSwimmingActionOriginal);
    f(object, name)
}
/// After the original leaf: this player's MoveY / ToggleSprint / Jump / Dive with the strokes' actions in.
#[no_mangle]
pub unsafe extern "C" fn CvrSwimmingActionAfter(object: *mut c_void, name: u64, original: f32) -> f32 {
    if name != MOVE_Y && name != TOGGLE_SPRINT && name != JUMP && name != DIVE_NAME {
        return original;
    }
    {
        let s = state();
        let now = now_us();
        if object as usize != s.input_object
            || s.input_owner != cvr_roomscale_player_identity()
            || now < s.input_owner_stamp
            || now - s.input_owner_stamp > 250000
        {
            return original;
        }
    }
    let x = original_action(object, MOVE_X);
    let y = original_action(object, MOVE_Y);
    if cvr_ladder_active() {
        return if name == MOVE_Y { cvr_ladder_mix_move(original, x, y) } else { original };
    }
    if y < -0.2 {
        cvr_swimming_reset_input();
        return original;
    }
    let manual = x.abs() > 0.15 || y.abs() > 0.15;
    let manual_sprint = original_action(object, TOGGLE_SPRINT) > 0.0 || original_action(object, SPRINT) > 0.0;
    {
        let mut s = state();
        s.manual = manual;
        s.manual_sprint = manual_sprint;
    }
    let action = if name == MOVE_Y {
        FORWARD
    } else if name == TOGGLE_SPRINT {
        BOOST
    } else if name == JUMP {
        ASCEND
    } else {
        DIVE
    };
    let value = if manual && (action == FORWARD || action == BOOST || action == DIVE) {
        0.0
    } else {
        cvr_swimming_native_action(action)
    };
    if action == FORWARD {
        state().automatic = value > 0.0;
    }
    if value > 0.0 {
        max(original, value)
    } else {
        original
    }
}
#[no_mangle]
pub unsafe extern "C" fn cvr_swimming_read_steering(direction: *mut Vec3, out_state: *mut i32) -> bool {
    let context = context_allowed();
    let s = state();
    let now = now_us();
    if !context
        || s.paused
        || !s.fresh(now)
        || !s.automatic
        || s.input_stamp == 0
        || now < s.input_stamp
        || now - s.input_stamp > 100000
        || direction.is_null()
        || out_state.is_null()
    {
        return false;
    }
    *direction = s.direction;
    *out_state = s.state;
    true
}
#[no_mangle]
pub extern "C" fn cvr_swimming_publish_state(player: usize, swim_state: i32, fast: i32, paused: bool, water_context: bool) {
    let mut s = state();
    if player != s.player || (!in_water(swim_state) && !water_context) || paused {
        s.clear();
    }
    s.paused = paused;
    s.water_context = water_context;
    s.player = player;
    s.state = swim_state;
    s.fast = fast.clamp(-1, 1);
    s.stamp = now_us();
}
#[no_mangle]
pub extern "C" fn cvr_swimming_reset_input() {
    state().clear();
}
#[no_mangle]
pub unsafe extern "C" fn cvr_swimming_update_input(controllers: *const VrController, manual_back: bool, out: *mut SwimInput) {
    let c = *controllers;
    let context = context_allowed();
    {
        let mut s = state();
        if !context || s.paused || !s.present(now_us()) {
            s.clear();
            *out = SwimInput::default();
            return;
        }
    }
    let mut head = HeadPose::default();
    let mut hands = [HeadPose::default(); 2];
    let (mut sequence, mut stamp) = (0u64, 0u64);
    let tracked = c.left_hand_valid
        && c.right_hand_valid
        && super::xr_calls::gesture_hand_frame(&mut head, hands.as_mut_ptr(), &mut sequence, &mut stamp, false)
        && head.valid
        && hands[0].valid
        && hands[1].valid;
    let mut sample = Sample::default();
    if tracked {
        sample.head = Vec3 {
            x: head.pos[0],
            y: head.pos[1],
            z: head.pos[2],
        };
        sample.orientation = Quat {
            x: head.ori[0],
            y: head.ori[1],
            z: head.ori[2],
            w: head.ori[3],
        };
        for i in 0..2 {
            sample.hands[i] = hand_in_tracking_space(
                sample.head,
                sample.orientation,
                Vec3 {
                    x: hands[i].pos[0],
                    y: hands[i].pos[1],
                    z: hands[i].pos[2],
                },
            );
        }
        sample.sequence = sequence;
        sample.stamp_us = stamp;
        sample.origin = head.origin_serial;
        sample.valid = true;
    }
    let breaststroke = super::live_reads::breaststroke_swim();
    let mut s = state();
    let now = now_us();
    if !s.present(now) {
        s.clear();
        *out = SwimInput::default();
        return;
    }
    let enabled = !manual_back && tracked && breaststroke != 0 && !s.paused;
    let motion = s.gesture.update(&sample, now, enabled);
    let ascent = s.ascent.update(&sample, now, enabled);
    s.tracking = tracked;
    if motion.stroke {
        s.strokes += 1;
    }
    if ascent.stroke {
        s.ascents += 1;
        s.gesture.reset();
    }
    s.direction = if tracked {
        rotate_vector(sample.orientation, Vec3 { x: 0.0, y: 0.0, z: -1.0 })
    } else {
        Vec3::default()
    };
    let ascending = ascent.forward > 0.0 || ascent.stroke;
    s.input = SwimInput {
        forward: if ascending { 0.0 } else { motion.forward },
        water: true,
        ascend: ascent.forward,
        dive: !ascending && s.state == 1 && motion.forward > 0.15 && s.direction.y < -0.25,
        boost: !ascending && motion.boost,
    };
    s.input_stamp = now;
    *out = s.input;
}
#[no_mangle]
pub unsafe extern "C" fn cvr_swimming_sprint_input(wanted: bool) -> bool {
    let context = context_allowed();
    let mut s = state();
    let now = now_us();
    if !context || s.paused || !s.fresh(now) || !s.input.water {
        s.sprint.reset();
        s.button = false;
        return false;
    }
    let fast = s.fast;
    s.button = s.sprint.update(wanted, fast, now);
    s.button
}
#[no_mangle]
pub unsafe extern "C" fn cvr_swimming_script_action(owner: usize, name: u64, just_pressed: bool) -> f32 {
    let action = if name == DIVE_NAME {
        DIVE
    } else if just_pressed {
        return 0.0;
    } else if name == MOVE_Y {
        FORWARD
    } else if name == TOGGLE_SPRINT {
        BOOST
    } else if name == JUMP {
        ASCEND
    } else {
        return 0.0;
    };
    if !cvr_swimming_is_player(owner) {
        return 0.0;
    }
    cvr_swimming_native_action(action)
}
#[no_mangle]
pub extern "C" fn cvr_swimming_is_player(owner: usize) -> bool {
    let s = state();
    owner != 0 && owner == s.player
}
#[no_mangle]
pub unsafe extern "C" fn cvr_swimming_debug_value(index: i32) -> f32 {
    if (20..=23).contains(&index) {
        return cvr_swimming_native_action(index - 20);
    }
    let s = state();
    match index {
        0 => s.state as f32,
        1 => s.fast as f32,
        2 => s.strokes as f32,
        3 => s.gesture.current_phase() as i32 as f32,
        4 => s.input.forward,
        5 => s.button as i32 as f32,
        6 => {
            if s.stamp != 0 {
                now_us().wrapping_sub(s.stamp) as f32 * 0.001
            } else {
                -1.0
            }
        }
        7 => s.input.water as i32 as f32,
        8 => s.tracking as i32 as f32,
        9 => s.input.ascend,
        10 => s.ascents as f32,
        11 => s.automatic as i32 as f32,
        12 => (s.input_object != 0 && s.input_owner == cvr_roomscale_player_identity()) as i32 as f32,
        13 => s.water_context as i32 as f32,
        14 => s.input.boost as i32 as f32,
        15 => s.gesture.speed(),
        16 => cvr_cpp_swimming_script_hooks_active() as i32 as f32,
        _ => -1.0,
    }
}

// ---- 2.51 inlined action-table reader hooks ----
//
// In game 2.51 the shared leaf CName action-table reader (2.31 0x4C6C9C, 2.5 0x648ECC) was inlined into every caller:
// - StateGameScriptInterface::GetActionValue / IsActionJustPressed are already swapped natively by action_reads.rs.
// - StateGameScriptInterface::IsMoveInputConsiderable (0x2317BB0) and GetInputHeading (0x2317D50) inline MoveX/MoveY
//   reads from *(self + 0x98) (input_object).
// - Native locomotion MoveXY sampling (sub_1436A00D0) inlines MoveX ([rdi+0x90]) and MoveY (xmm0 at 0x36A01E5, 11 bytes
//   before OnFootMoveXY's hook at 0x36A01F0) directly from *(context + 0x10).

const LOCOMOTION_MOVE_Y: usize = 0x36A_01E5;
const LOCOMOTION_MOVE_Y_BYTES: &str = "F3 0F 10 0D A7 F2 35 01 0F 28 D8";
const LOCOMOTION_MOVE_Y_REPLACE: usize = 8;

const IS_MOVE_INPUT_CONSIDERABLE: usize = 0x231_7BB0;
const GET_INPUT_HEADING: usize = 0x231_7D50;
const SCRIPT_INTERFACE_PROLOGUE: &str = "48 89 5C 24 08 48 89 6C 24 10 48 89 74 24 18 57 48 83 EC 50";

/// StateGameScriptInterface.inputObject (+0x98 = 152, verified in sub_142316340 / sub_142317BB0 / sub_142317D50).
const SCRIPT_INTERFACE_INPUT_OFFSET: usize = 0x98;

type IsMoveInputFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut bool);
type GetInputHeadingFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut f32);

static mut ORIG_IS_MOVE_INPUT: *mut c_void = core::ptr::null_mut();
static mut ORIG_GET_INPUT_HEADING: *mut c_void = core::ptr::null_mut();
static LOCOMOTION_PATCHED: AtomicBool = AtomicBool::new(false);

/// SEH-guarded read of an action's float value (+0x0C) from the 48-byte stride CName table at *(input + 8), count *(input + 20).
unsafe fn read_action_table_value(input: usize, name: u64) -> f32 {
    if input == 0 {
        return 0.0;
    }
    let Some(base) = read::<usize>(input + 8).filter(|&p| p != 0) else {
        return 0.0;
    };
    let Some(count) = read::<u32>(input + 20) else {
        return 0.0;
    };
    let n = (count as usize).min(1024);
    for i in 0..n {
        let entry = base + i * 48;
        if read::<u64>(entry) == Some(name) {
            return read::<f32>(entry + 12).unwrap_or(0.0);
        }
    }
    0.0
}

fn is_bound_player_input(input: usize) -> bool {
    if input == 0 {
        return false;
    }
    let s = state();
    let now = now_us();
    input == s.input_object
        && s.input_owner == cvr_roomscale_player_identity()
        && now >= s.input_owner_stamp
        && now - s.input_owner_stamp <= 250_000
}

/// Mixes swimming breaststroke / ladder climb into raw MoveY for the player's own input object.
unsafe fn mix_move_y_for_input(input: usize, raw_x: f32, raw_y: f32, update_swimming_state: bool) -> f32 {
    if cvr_ladder_active() {
        return cvr_ladder_mix_move(raw_y, raw_x, raw_y);
    }
    if raw_y < -0.2 {
        if update_swimming_state {
            cvr_swimming_reset_input();
        }
        return raw_y;
    }
    let manual = raw_x.abs() > 0.15 || raw_y.abs() > 0.15;
    if update_swimming_state {
        let manual_sprint = read_action_table_value(input, TOGGLE_SPRINT) > 0.0
            || read_action_table_value(input, SPRINT) > 0.0;
        let mut s = state();
        s.manual = manual;
        s.manual_sprint = manual_sprint;
    }
    let value = if manual {
        0.0
    } else {
        cvr_swimming_native_action(FORWARD)
    };
    if update_swimming_state {
        state().automatic = value > 0.0;
    }
    if value > 0.0 {
        max(raw_y, value)
    } else {
        raw_y
    }
}

/// Called from the trampoline at sub_1436A00D0+0x115 (0x36A01E5), right after raw MoveY lands in xmm0 and before
/// `movaps xmm3, xmm0` / `movss [rdi+94h], xmm0` (OnFootMoveXY).
#[no_mangle]
pub unsafe extern "C" fn CvrSwimmingLocomotionMoveY(move_struct: *mut c_void, raw_move_y: f32) -> f32 {
    if move_struct.is_null() || (!cvr_swimming_active() && !cvr_ladder_active()) {
        return raw_move_y;
    }
    let input = cvr_cpp_swimming_player_input_object(move_struct);
    if input == 0 {
        return raw_move_y;
    }
    {
        let mut s = state();
        s.input_object = input;
        s.input_owner = cvr_roomscale_player_identity();
        s.input_owner_stamp = now_us();
    }
    let raw_x = read::<f32>(move_struct as usize + 0x90).unwrap_or(0.0);
    mix_move_y_for_input(input, raw_x, raw_move_y, true)
}

unsafe extern "system" fn is_move_input_considerable_detour(self_: *mut c_void, frame: *mut c_void, out: *mut bool) {
    let orig: IsMoveInputFn = core::mem::transmute(ORIG_IS_MOVE_INPUT);
    orig(self_, frame, out);
    if out.is_null() || *out || self_.is_null() || (!cvr_swimming_active() && !cvr_ladder_active()) {
        return;
    }
    let Some(input) = read::<usize>(self_ as usize + SCRIPT_INTERFACE_INPUT_OFFSET) else {
        return;
    };
    if !is_bound_player_input(input) {
        return;
    }
    let raw_x = read_action_table_value(input, MOVE_X);
    let raw_y = read_action_table_value(input, MOVE_Y);
    let mixed_y = mix_move_y_for_input(input, raw_x, raw_y, false);
    if mixed_y.abs() > 0.0 {
        *out = true;
    }
}

unsafe extern "system" fn get_input_heading_detour(self_: *mut c_void, frame: *mut c_void, out: *mut f32) {
    let orig: GetInputHeadingFn = core::mem::transmute(ORIG_GET_INPUT_HEADING);
    orig(self_, frame, out);
    if out.is_null() || self_.is_null() || (!cvr_swimming_active() && !cvr_ladder_active()) {
        return;
    }
    let Some(input) = read::<usize>(self_ as usize + SCRIPT_INTERFACE_INPUT_OFFSET) else {
        return;
    };
    if !is_bound_player_input(input) {
        return;
    }
    let raw_x = read_action_table_value(input, MOVE_X);
    let raw_y = read_action_table_value(input, MOVE_Y);
    let mixed_y = mix_move_y_for_input(input, raw_x, raw_y, false);
    if (mixed_y - raw_y).abs() > 1e-6 && (raw_x != 0.0 || mixed_y != 0.0) {
        *out = atan2(raw_x, mixed_y) * -57.295776;
    }
}

/// Trampoline at 0x36A01E5 (replaces `movss xmm1, cs:Y` [1.0f]): calls `callback(rcx=rdi, xmm1=xmm0) -> xmm0`,
/// preserves rflags / volatile GPRs / xmm2..xmm5, reproduces `movss xmm1, [rip+5]` (1.0f), and jumps to `site + 8`.
fn locomotion_move_y_stub(at: usize, site: usize, callback: u64) -> Code {
    let mut c = Code::new(at);
    // Save rflags, volatile GPRs (rax, rcx, rdx, r8-r11) and rbp.
    c.bytes(&[0x9C, 0x50, 0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53, 0x55]);
    // Save xmm0..xmm5 (6 * 16 = 0x60 bytes).
    c.bytes(&[0x48, 0x83, 0xEC, 0x60]);
    c.bytes(&[0x0F, 0x11, 0x04, 0x24]);
    c.bytes(&[0x0F, 0x11, 0x4C, 0x24, 0x10]);
    c.bytes(&[0x0F, 0x11, 0x54, 0x24, 0x20]);
    c.bytes(&[0x0F, 0x11, 0x5C, 0x24, 0x30]);
    c.bytes(&[0x0F, 0x11, 0x64, 0x24, 0x40]);
    c.bytes(&[0x0F, 0x11, 0x6C, 0x24, 0x50]);
    // Align rsp to 16 bytes + 32-byte Win64 shadow space.
    c.bytes(&[0x48, 0x89, 0xE5, 0x48, 0x83, 0xE4, 0xF0, 0x48, 0x83, 0xEC, 0x20]);
    // rcx = rdi (move_struct), xmm1 = xmm0 (raw MoveY); call callback -> xmm0 (new MoveY).
    c.bytes(&[0x48, 0x89, 0xF9, 0x0F, 0x28, 0xC8]);
    c.mov_rax(callback).bytes(&[0xFF, 0xD0]);
    // Restore rsp and store updated f32 into the saved xmm0 slot before reloading xmm0..xmm5.
    c.bytes(&[0x48, 0x89, 0xEC, 0xF3, 0x0F, 0x11, 0x04, 0x24]);
    c.bytes(&[0x0F, 0x10, 0x04, 0x24]);
    c.bytes(&[0x0F, 0x10, 0x4C, 0x24, 0x10]);
    c.bytes(&[0x0F, 0x10, 0x54, 0x24, 0x20]);
    c.bytes(&[0x0F, 0x10, 0x5C, 0x24, 0x30]);
    c.bytes(&[0x0F, 0x10, 0x64, 0x24, 0x40]);
    c.bytes(&[0x0F, 0x10, 0x6C, 0x24, 0x50]);
    c.bytes(&[0x48, 0x83, 0xC4, 0x60]);
    c.bytes(&[0x5D, 0x41, 0x5B, 0x41, 0x5A, 0x41, 0x59, 0x41, 0x58, 0x5A, 0x59, 0x58, 0x9D]);
    // Reproduce `movss xmm1, [1.0f]` (`movss xmm1, dword ptr [rip+5]`), then jump to site + 8 (0x36A01ED).
    c.bytes(&[0xF3, 0x0F, 0x10, 0x0D, 0x05, 0x00, 0x00, 0x00]);
    c.jmp(site + LOCOMOTION_MOVE_Y_REPLACE);
    c.bytes(&1.0f32.to_le_bytes());
    c
}

/// Installed from hook_table.rs (Boot, 101): hooks the 2.51 inlined MoveY locomotion site and the two
/// StateGameScriptInterface MoveX/MoveY readers (IsMoveInputConsiderable, GetInputHeading).
#[no_mangle]
pub unsafe extern "C" fn cvr_hook_swimming_actions_install() -> bool {
    let base = image_base();
    if base == 0 {
        return false;
    }
    let loco_site = base + LOCOMOTION_MOVE_Y;
    let Some(loco_pat) = Pattern::parse(LOCOMOTION_MOVE_Y_BYTES) else { return false };
    let Some(iface_pat) = Pattern::parse(SCRIPT_INTERFACE_PROLOGUE) else { return false };
    if !expect(loco_site, &loco_pat)
        || !expect(base + IS_MOVE_INPUT_CONSIDERABLE, &iface_pat)
        || !expect(base + GET_INPUT_HEADING, &iface_pat)
    {
        return false;
    }
    let detours = [
        Detour {
            name: "IsMoveInputConsiderable",
            target: IS_MOVE_INPUT_CONSIDERABLE,
            absolute: false,
            detour: is_move_input_considerable_detour as *const c_void,
            original: core::ptr::addr_of_mut!(ORIG_IS_MOVE_INPUT),
            expect: Some(SCRIPT_INTERFACE_PROLOGUE),
        },
        Detour {
            name: "GetInputHeading",
            target: GET_INPUT_HEADING,
            absolute: false,
            detour: get_input_heading_detour as *const c_void,
            original: core::ptr::addr_of_mut!(ORIG_GET_INPUT_HEADING),
            expect: Some(SCRIPT_INTERFACE_PROLOGUE),
        },
    ];
    if install_chain("swimming-actions", &detours).is_err() {
        return false;
    }
    if !LOCOMOTION_PATCHED.swap(true, Ordering::AcqRel) {
        let Some(tramp) = allocate(loco_site, 256) else {
            LOCOMOTION_PATCHED.store(false, Ordering::Release);
            return false;
        };
        let stub = locomotion_move_y_stub(tramp, loco_site, CvrSwimmingLocomotionMoveY as *const () as u64);
        if stub.len() > 256 {
            LOCOMOTION_PATCHED.store(false, Ordering::Release);
            return false;
        }
        stub.commit();
        patch_jump(loco_site, LOCOMOTION_MOVE_Y_REPLACE, tramp);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locomotion_stub_encodes_1f_constant_and_return_jump() {
        let stub = locomotion_move_y_stub(0x1000_0000, 0x1000_1000, 0x2000_0000);
        let b = stub.as_slice();
        assert!(b.len() <= 256);
        // Trailing 17 bytes: movss xmm1,[rip+5] (8) + jmp rel32 (5) + 1.0f (4)
        let tail = &b[b.len() - 17..];
        assert_eq!(&tail[..8], &[0xF3, 0x0F, 0x10, 0x0D, 0x05, 0x00, 0x00, 0x00]);
        assert_eq!(tail[8], 0xE9);
        assert_eq!(&tail[13..17], &1.0f32.to_le_bytes());
        let jmp_from = 0x1000_0000usize + b.len() - 4;
        let rel = i32::from_le_bytes([tail[9], tail[10], tail[11], tail[12]]) as isize;
        assert_eq!((jmp_from as isize + rel) as usize, 0x1000_1000 + LOCOMOTION_MOVE_Y_REPLACE);
    }
}

// The swim module's natives (formerly src/Natives/Swimming.cpp), registered by src/Natives/Registration.cpp.

/// SetVRSwimmingState(player: handle:PlayerPuppet, state: Int32, fast: Int32, paused: Int32, waterContext: Int32)
/// -> Int32 (always 1).
#[no_mangle]
pub unsafe extern "C" fn SetVRSwimmingState(_this: *mut c_void, frame: *mut red4ext_abi::stack::StackFrame, out: *mut i32, _unused: i64) {
    let mut player = red4ext_abi::handle::Handle::null();
    let (mut state, mut fast, mut paused, mut water_context) = (-1i32, -1i32, 0i32, 0i32);
    if let Some(frame) = frame.as_mut() {
        frame.get_parameter(&mut player);
        frame.get_parameter(&mut state);
        frame.get_parameter(&mut fast);
        frame.get_parameter(&mut paused);
        frame.get_parameter(&mut water_context);
        frame.finish_params();
    }
    cvr_swimming_publish_state(player.instance as usize, state, fast, paused != 0, water_context != 0);
    if !out.is_null() {
        *out = 1;
    }
}
/// GetVRSwimmingDebug(index: Int32) -> Float.
#[no_mangle]
pub unsafe extern "C" fn GetVRSwimmingDebug(_this: *mut c_void, frame: *mut red4ext_abi::stack::StackFrame, out: *mut f32, _unused: i64) {
    let mut index = 0i32;
    if let Some(frame) = frame.as_mut() {
        frame.get_parameter(&mut index);
        frame.finish_params();
    }
    if !out.is_null() {
        *out = cvr_swimming_debug_value(index);
    }
}
