#pragma once
#include <cstdint>

namespace cvr::roomscale::sites {
// CP2077 2.31, EXE SHA256 a7de82945c03e041fc7339fcf9066224d98db2f5d80fea50f7947bb350a60991.
// See docs/cp2077-native-vr-off-21236.md and roomscale_hook_abi_20260919.md.
struct Site { uintptr_t rva; const char* bytes; };
inline constexpr Site CctMove{0x6CDDE0, "488BC455535657488D68984881EC48010000"};
inline constexpr Site Velocity{0x69EE60, "48895C24084889742410574883EC50488BF1"};
inline constexpr Site SolverCall{0x36B8277, "E8E46BFEFC"};
inline constexpr uintptr_t SolverVelocityReturn = 0x36B827C;
inline constexpr Site SwimmingDivingCall{0x36B4DA7, "E8B4A0FEFC"};
inline constexpr uintptr_t SwimmingDivingVelocityReturn = 0x36B4DAC;
inline constexpr Site SwimmingSurfaceCall{0x36B62AB, "E8B08BFEFC"};
inline constexpr uintptr_t SwimmingSurfaceVelocityReturn = 0x36B62B0;
inline constexpr Site PhysicsProperty{0x6B4190, "48895C240848896C24104889742418574883EC50418BF08BDA448B"};
inline constexpr uintptr_t PhysicalProviderVtable = 0x47B0BF0;
inline constexpr uintptr_t PhysicalAdapterVtable = 0x47B0D28;
inline constexpr uintptr_t CctBackendVtable = 0x448ED40;
}
