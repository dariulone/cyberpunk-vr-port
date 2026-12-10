#include "Render/WorldMarkerShader.hpp"
#include "WorldMarkerShaderCode.hpp"
#include <atomic>
#include <cstring>
#include <iterator>

#if !CVR_RUST_VRIK
extern void Log(const char*,...);
#endif

namespace cvr::markers {
namespace {
// The flat ink vertex shaders of 2.51 (engine\shader_final.cache), by container length and DXBC digest, each with
// its replacement from Render/WorldMarkers.hlsl. 2.51 shifted CameraShaderConsts cameraEye (+848 -> +852) and
// merged ui_default_element / ui_text_element / ui_default_nine_slice_element into one 3494-byte VS guarded by
// GlobalShaderConsts[32].x.
struct Variant { uint32_t length; unsigned char digest[16]; const unsigned char* code; size_t size; };
constexpr Variant variants[]={
    {3042,{0xc4,0x74,0x45,0x22,0xaa,0x9c,0xd4,0xa2,0x6d,0xaa,0xae,0xb0,0xcd,0x97,0x45,0xab},bytecode::Sprite,sizeof(bytecode::Sprite)},
    {3442,{0x02,0x29,0x96,0x48,0xe9,0x66,0xfc,0xa2,0x5f,0x03,0x8f,0xa4,0xf9,0xa1,0x0b,0x45},bytecode::Procedural,sizeof(bytecode::Procedural)},
    {3494,{0x76,0xb7,0x74,0x65,0x5a,0x32,0x2a,0x20,0x6f,0x89,0x2a,0x2e,0x41,0x6d,0xaa,0xfa},bytecode::SpriteStereo,sizeof(bytecode::SpriteStereo)},
    {3302,{0x4f,0x01,0x48,0x9b,0xec,0xe2,0x7c,0x72,0x1c,0xf1,0x1c,0x83,0xf5,0x47,0x9e,0x97},bytecode::SpriteStereoOne,sizeof(bytecode::SpriteStereoOne)},
};
static_assert(sizeof(Variant) == 40, "mirrored by rust/crates/cvr-render/src/world_marker_shader.rs");
#if CVR_RUST_VRIK
}
}
// The recognition is Rust's; this table (the generated replacements) is handed to it while the DLL initialises.
#if !CVR_RUST_VRIK || CVR_RUST_TEST_FACADES   // the plugin's table is rust/crates/cvr-render/src/world_marker_shader.rs' (its DXIL compiled by build.rs)
extern "C" void cvr_world_marker_shaders_attach(const void* table, size_t count);
namespace {
const bool attached = (cvr_world_marker_shaders_attach(cvr::markers::variants, std::size(cvr::markers::variants)), true);
}
#endif
#else
std::atomic<unsigned> installed{0};
std::atomic<bool> failed{false};
int VariantOf(const D3D12_SHADER_BYTECODE& bc) {
    if(!bc.pShaderBytecode || bc.BytecodeLength<20) return -1;
    const auto* b=static_cast<const unsigned char*>(bc.pShaderBytecode);
    if(std::memcmp(b,"DXBC",4)) return -1;
    for(int i=0;i<int(std::size(variants));++i)
        if(bc.BytecodeLength==variants[i].length && !std::memcmp(b+4,variants[i].digest,16)) return i;
    return -1;
}
}
D3D12_SHADER_BYTECODE VertexShaderCode(bool procedural) {
    // Native pixel shaders are SM6. D3D12 rejects a pipeline that mixes them
    // with FXC/SM5 vertex shaders, so compile with DXC at build time and embed.
    const auto& v=variants[procedural ? 1 : 0];
    return {v.code,v.size};
}
bool VertexShaderReplacement(const D3D12_SHADER_BYTECODE& original,D3D12_SHADER_BYTECODE& replacement) {
    const int variant=VariantOf(original);
    if(variant<0) return false;
    replacement={variants[variant].code,variants[variant].size};return true;
}
void VertexShaderResult(const D3D12_SHADER_BYTECODE& original,bool success) {
    const int variant=VariantOf(original);
    if(variant<0) return;
    if(!success) { failed.store(true,std::memory_order_release);Log("[world-markers] VS pipeline rejected; tagging disabled\n"); }
    else {
        const unsigned bit=1u<<variant;
        if(!(installed.fetch_or(bit,std::memory_order_acq_rel)&bit))
            Log("[world-markers] native ink VS variant %d installed\n",variant);
    }
}
// Every pipeline of the family is replaced when it is created, so the first one built proves the path; a tagged
// vertex can only reach a pipeline that went through it. Any rejection turns tagging off for good.
bool VertexShadersReady() { return installed.load(std::memory_order_acquire)!=0 && !failed.load(std::memory_order_acquire); }
}
#endif
