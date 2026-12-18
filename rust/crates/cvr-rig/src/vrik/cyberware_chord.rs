//! CyberwareChord (formerly src/Hooks/CyberwareChord.cpp): the arm cyberware's chord, L3 with the grip held half a
//! second, claimed from the raw XR buttons before the deferred L3/D-pad and grip consumers see them.
//!
//! DELIVERY. A fired chord on foot (or in a passenger seat / scanner) is handed directly to the game's main-thread
//! mechanic via VRCyberwareChordTake -> PlayerPuppet.ActivateIconicCyberware, regardless of window foreground focus.
//! Synthesizing a zero-length VK_F18 tap via SendInput was dropped by Cyberpunk's RawInput / `<hold timeout="0.2"/>`
//! pipeline and flipped the HUD to keyboard prompts; calling ActivateIconicCyberware directly keeps all native item,
//! cooldown, phone-call, focus-mode (Overclock) and vehicle-mask checks without relying on OS keyboard injection.
use super::xinput::InputControls;
use cvr_input::cyberware_hold::CyberwareHold;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

static ROAD_WARRIOR_DRIVE_CYBERWARE: AtomicBool = AtomicBool::new(false);

/// When true (Road Warrior perk owned), `L3 + Left Grip` activates iconic cyberware (Sandevistan / Berserk /
/// Overclock) in vehicles instead of hijacking to Autopilot.
pub fn set_road_warrior_drive_cyberware(on: bool) {
    ROAD_WARRIOR_DRIVE_CYBERWARE.store(on, Ordering::Relaxed);
}

extern "C" {
    static CyberpunkVR_RuntimeDiagnostics: i32;
    static CyberpunkVR_CyberwareChordSent: AtomicU64;
    static CyberpunkVR_TwoHandActive: i32;
    static CyberpunkVR_CarryLeft: i32;
    static g_hasWeaponEquipped: bool;
    fn cvr_cpp_menu_mode() -> i32;
    fn cvr_cpp_vrui_captures_input() -> bool;
    fn cvr_cpp_keypad_input_active() -> bool;
    fn cvr_cpp_device_cam_active() -> bool;
    fn cvr_cpp_braindance_active() -> bool;
    fn cvr_cpp_pose_scene_tier() -> i32;
    fn cvr_cpp_is_driving() -> bool;
}

static CHORD: Mutex<CyberwareHold> = Mutex::new(CyberwareHold::new());
/// Until when a fired chord may still be dispatched (VRIK_ClockMs).
static PENDING_UNTIL: AtomicU64 = AtomicU64::new(0);
/// A chord that fired with the game window behind: until when the script side may still take it.
static SCRIPT_UNTIL: AtomicU64 = AtomicU64::new(0);
/// A chord that fired in the driver seat: until when the driving mechanic may still take it (the autopilot).
static AUTOPILOT_UNTIL: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    // SAFETY: a function pointer the tests set, or GetTickCount64.
    unsafe { super::gestures::now_ms() }
}
fn allowed() -> bool {
    let mut c = InputControls::default();
    // SAFETY: C++ services; the struct is filled in place.
    unsafe {
        super::live_reads::input_controls(&mut c);
        c.xinput_hook != 0
            && cvr_cpp_menu_mode() == 0
            && !cvr_cpp_vrui_captures_input()
            && !cvr_cpp_keypad_input_active()
            && !cvr_cpp_device_cam_active()
            && !cvr_cpp_braindance_active()
            && cvr_cpp_pose_scene_tier() <= 1
    }
}

fn offhand_holding_weapon() -> bool {
    // SAFETY: plain i32 globals updated by two_hand.rs / provider.rs.
    unsafe {
        core::ptr::read_volatile(&raw const CyberpunkVR_TwoHandActive) != 0
            || core::ptr::read_volatile(&raw const CyberpunkVR_CarryLeft) != 0
    }
}

/// Called with the raw XR buttons; true while the chord claims L3 and the grip from their other consumers.
#[no_mangle]
pub extern "C" fn cvr_cyberware_chord_update(l3: bool, grip: f32, r3: bool, input_active: bool) -> bool {
    let mut chord = CHORD.lock().unwrap_or_else(|p| p.into_inner());
    // While the off-hand is actively holding a two-handed foregrip or carrying a weapon in the left hand,
    // clicking the stick (e.g. D-pad emulation or sprint) must never claim the chord or zero the grip.
    let allowed = input_active && allowed() && !offhand_holding_weapon();
    let now = now_ms();
    let result = chord.step(l3, grip, r3, allowed, now);
    if !allowed || r3 {
        PENDING_UNTIL.store(0, Ordering::Release);
    } else if result.fire {
        PENDING_UNTIL.store(now + 200, Ordering::Release);
    }
    result.claimed
}

/// Called by the game's input poll: arms the main-thread script/native pickup (or the driver-seat autopilot).
#[no_mangle]
pub extern "C" fn cvr_cyberware_chord_dispatch() {
    let until = PENDING_UNTIL.swap(0, Ordering::AcqRel);
    if until == 0 || now_ms() >= until || !allowed() {
        return;
    }
    // SAFETY: C++ services and diagnostics counters.
    unsafe {
        // IN THE DRIVER SEAT: when unarmed without Road Warrior, the chord still queues Autopilot.
        // When Road Warrior is owned or a weapon is drawn in DriverCombat, route the chord to iconic
        // cyberware (Sandevistan / Berserk / Overclock) so Road Warrior works natively in VR vehicles.
        if cvr_cpp_is_driving()
            && !ROAD_WARRIOR_DRIVE_CYBERWARE.load(Ordering::Relaxed)
            && !g_hasWeaponEquipped
        {
            AUTOPILOT_UNTIL.store(now_ms() + 500, Ordering::Release);
            return;
        }
        // Always deliver via VRCyberwareChordTake -> PlayerPuppet.ActivateIconicCyberware so activation does not
        // depend on SendInput(VK_F18), Input Loader bindings, RawInput scancodes, or foreground focus.
        SCRIPT_UNTIL.store(now_ms() + 500, Ordering::Release);
        if CyberpunkVR_RuntimeDiagnostics != 0 {
            CyberpunkVR_CyberwareChordSent.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// True once for a fired cyberware chord (VRCyberwareChordTake). Half a second: a chord the script side did not
/// take by then (a load, a pause) is not run later.
#[no_mangle]
pub extern "C" fn cvr_cyberware_chord_take() -> bool {
    let until = SCRIPT_UNTIL.swap(0, Ordering::AcqRel);
    until != 0 && now_ms() < until && allowed()
}
/// True once for a chord that fired in the driver seat, where it switches the autopilot (VRAutopilotChordTake).
#[no_mangle]
pub extern "C" fn cvr_autopilot_chord_take() -> bool {
    let until = AUTOPILOT_UNTIL.swap(0, Ordering::AcqRel);
    // SAFETY: the player state's flag.
    until != 0 && now_ms() < until && unsafe { cvr_cpp_is_driving() }
}

