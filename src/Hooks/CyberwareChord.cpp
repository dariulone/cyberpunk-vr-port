#include "Hooks/CyberwareChord.hpp"
#include "Hooks/KeypadInput.hpp"
#include "Anim/CharacterRig.hpp"   // VRIK_ClockMs
#include "Camera/CameraState.hpp"
#include "Core/VrCoreShared.hpp"
#include "Core/LiveControls.hpp"
#include "Overlay/VrOverlay.hpp"
#include "Utils/DebugGate.hpp"
#include <atomic>
#include <mutex>
#include <windows.h>

// The export is defined in src/Hooks/InputServices.cpp (both builds); the C++ chord (rust/crates/cvr-rig/src/vrik/
// cyberware_chord.rs under CVR_RUST_VRIK) asks the foreground and sends the key through src/Hooks/HookServices.cpp.
extern "C" std::atomic<uint64_t> CyberpunkVR_CyberwareChordSent;
extern "C" int CyberpunkVR_TwoHandActive;
extern "C" int CyberpunkVR_CarryLeft;
namespace {
cvr::input::CyberwareHold chord;
std::mutex mutex;
std::atomic<uint64_t> pendingUntil{};
// A fired chord awaiting main-thread pickup through VRCyberwareChordTake.
std::atomic<uint64_t> scriptUntil{};
bool Allowed() {
    return g_liveControls.xrXInputHook!=0 && g_menuModeValue==0 && !cvr::vrui::CapturesInput() && !cvr::input::KeypadInputActive() &&
           !DeviceCamActive() && !g_bdActive.load(std::memory_order_relaxed) &&
           g_sceneTier.load(std::memory_order_relaxed)<=1;
}
bool OffhandHoldingWeapon() {
    return CyberpunkVR_TwoHandActive!=0 || CyberpunkVR_CarryLeft!=0;
}
}
bool cvr::input::UpdateCyberwareChord(bool l3,float grip,bool r3,bool inputActive) {
    std::lock_guard lock(mutex);
    const bool allowed=inputActive && Allowed() && !OffhandHoldingWeapon();
    const auto now=VRIK_ClockMs();
    const auto result=chord.Step(l3,grip,r3,allowed,now);
    if(!allowed || r3)pendingUntil.store(0,std::memory_order_release);
    else if(result.fire)pendingUntil.store(now+200,std::memory_order_release);
    return result.claimed;
}
void cvr::input::DispatchCyberwareChord() {
    const auto until=pendingUntil.exchange(0,std::memory_order_acq_rel);
    if(!until || VRIK_ClockMs()>=until || !Allowed())return;
    // Always deliver via VRCyberwareChordTake -> PlayerPuppet.ActivateIconicCyberware so activation does not
    // depend on SendInput(VK_F18), Input Loader bindings, RawInput scancodes, or foreground focus.
    scriptUntil.store(VRIK_ClockMs()+500,std::memory_order_release);
    CVR_DIAGNOSTIC(++CyberpunkVR_CyberwareChordSent);
}
bool cvr::input::TakeCyberwareChord() {
    const auto until=scriptUntil.exchange(0,std::memory_order_acq_rel);
    // Half a second: a chord the script side did not take by then (a load, a pause) is not run later.
    return until && VRIK_ClockMs()<until && Allowed();
}
