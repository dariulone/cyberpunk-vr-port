// vram_check [gigabytes] [minutes]: does the video memory keep what is written to it at the clocks it runs at now?
//
// Every word of the memory taken gets a value made from its place and the pass; it is copied from buffer to buffer and
// read back by a compute shader that counts the words that differ. No clock or setting is touched. A healthy card finds
// none, ever: one wrong word is a memory (or core) that runs too fast.
#include <windows.h>

#include <d3d12.h>
#include <d3dcompiler.h>
#include <dxgi1_6.h>
#include <wrl/client.h>

#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <vector>

using Microsoft::WRL::ComPtr;

namespace {

constexpr uint64_t kBuffer = 512ull << 20;
constexpr uint32_t kGroup = 256, kWordsAtOnce = 16;    // a thread takes 16 words
constexpr const char* kShader = R"(
RWByteAddressBuffer memory : register(u0);
RWByteAddressBuffer result : register(u1);            // wrong words, wrong bits, then the first few: address, expected, got
cbuffer C : register(b0) { uint first, buffer_index, seed, verify; };
uint value(uint word) {
    uint x = word * 0x9E3779B9u ^ (buffer_index * 0x85EBCA6Bu + seed);
    x ^= x >> 15; x *= 0x2C1B3C6Du; x ^= x >> 12; x *= 0x297A2D39u; x ^= x >> 15;
    return (seed & 3u) == 3u ? ((word ^ seed >> 2) & 1u ? 0xFFFFFFFFu : 0u) : x;   // every other pass: all lines flip
}
[numthreads(256, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint word = first + id.x * 16u;
    uint4 e[4], g[4]; uint i;
    [unroll] for (i = 0; i < 4; ++i) e[i] = uint4(value(word + 4*i), value(word + 4*i + 1), value(word + 4*i + 2), value(word + 4*i + 3));
    if (verify == 0) {
        [unroll] for (i = 0; i < 4; ++i) memory.Store4(4 * word + 16 * i, e[i]);
        return;
    }
    [unroll] for (i = 0; i < 4; ++i) g[i] = memory.Load4(4 * word + 16 * i);
    uint bits = 0, words = 0;
    [unroll] for (i = 0; i < 4; ++i) { uint4 x = e[i] ^ g[i]; words += dot(uint4(x != 0), 1); bits += dot(countbits(x), 1); }
    if (words == 0) return;
    uint before, ignored;
    result.InterlockedAdd(0, words, before);
    result.InterlockedAdd(4, bits, ignored);
    if (before < 8) for (i = 0; i < 4; ++i) for (uint k = 0; k < 4; ++k) if (e[i][k] != g[i][k]) { result.Store4(16 + 16 * before, uint4(buffer_index, word + 4*i + k, e[i][k], g[i][k])); return; }
}
)";

void check(HRESULT hr, const char* what) {
    if (SUCCEEDED(hr)) return;
    std::printf("%s: %08lX\n", what, static_cast<unsigned long>(hr));
    std::exit(2);
}

}  // namespace

int main(int argc, char** argv) {
    const double gigabytes = argc > 1 ? std::atof(argv[1]) : 8, minutes = argc > 2 ? std::atof(argv[2]) : 10;
    ComPtr<IDXGIFactory6> factory;
    check(CreateDXGIFactory2(0, IID_PPV_ARGS(&factory)), "factory");
    ComPtr<IDXGIAdapter1> adapter;
    check(factory->EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IID_PPV_ARGS(&adapter)), "adapter");
    DXGI_ADAPTER_DESC1 about{};
    adapter->GetDesc1(&about);
    ComPtr<ID3D12Device> device;
    check(D3D12CreateDevice(adapter.Get(), D3D_FEATURE_LEVEL_12_0, IID_PPV_ARGS(&device)), "device");
    D3D12_COMMAND_QUEUE_DESC queue_desc{};
    queue_desc.Type = D3D12_COMMAND_LIST_TYPE_DIRECT;
    ComPtr<ID3D12CommandQueue> queue;
    check(device->CreateCommandQueue(&queue_desc, IID_PPV_ARGS(&queue)), "queue");
    ComPtr<ID3D12CommandAllocator> allocator;
    check(device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&allocator)), "allocator");
    ComPtr<ID3D12GraphicsCommandList> list;
    check(device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, allocator.Get(), nullptr, IID_PPV_ARGS(&list)), "list");
    list->Close();
    ComPtr<ID3D12Fence> fence;
    check(device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&fence)), "fence");
    const HANDLE event = CreateEventW(nullptr, FALSE, FALSE, nullptr);

    ComPtr<ID3DBlob> code, errors;
    if (FAILED(D3DCompile(kShader, std::strlen(kShader), nullptr, nullptr, nullptr, "main", "cs_5_1", D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &code, &errors))) {
        std::printf("%s\n", static_cast<const char*>(errors->GetBufferPointer()));
        return 2;
    }
    D3D12_ROOT_PARAMETER parameters[3]{};
    parameters[0].ParameterType = parameters[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_UAV;
    parameters[1].Descriptor.ShaderRegister = 1;
    parameters[2].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
    parameters[2].Constants.Num32BitValues = 4;
    D3D12_ROOT_SIGNATURE_DESC root_desc{3, parameters, 0, nullptr, D3D12_ROOT_SIGNATURE_FLAG_NONE};
    ComPtr<ID3DBlob> blob;
    check(D3D12SerializeRootSignature(&root_desc, D3D_ROOT_SIGNATURE_VERSION_1, &blob, &errors), "root signature");
    ComPtr<ID3D12RootSignature> root;
    check(device->CreateRootSignature(0, blob->GetBufferPointer(), blob->GetBufferSize(), IID_PPV_ARGS(&root)), "root signature");
    D3D12_COMPUTE_PIPELINE_STATE_DESC pipeline_desc{};
    pipeline_desc.pRootSignature = root.Get();
    pipeline_desc.CS = {code->GetBufferPointer(), code->GetBufferSize()};
    ComPtr<ID3D12PipelineState> pipeline;
    check(device->CreateComputePipelineState(&pipeline_desc, IID_PPV_ARGS(&pipeline)), "pipeline");

    const auto make = [&](uint64_t bytes, D3D12_HEAP_TYPE type, D3D12_RESOURCE_FLAGS flags, D3D12_RESOURCE_STATES state) {
        D3D12_HEAP_PROPERTIES heap{type};
        D3D12_RESOURCE_DESC desc{};
        desc.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
        desc.Width = bytes;
        desc.Height = desc.DepthOrArraySize = desc.MipLevels = 1;
        desc.SampleDesc.Count = 1;
        desc.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
        desc.Flags = flags;
        ComPtr<ID3D12Resource> r;
        const HRESULT hr = device->CreateCommittedResource(&heap, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED, &desc, state, nullptr, IID_PPV_ARGS(&r));
        return SUCCEEDED(hr) ? r : nullptr;
    };
    std::vector<ComPtr<ID3D12Resource>> memory;
    ComPtr<IDXGIAdapter3> adapter3;
    adapter.As(&adapter3);
    while (double(memory.size() + 1) * double(kBuffer) <= gigabytes * double(1ull << 30)) {
        DXGI_QUERY_VIDEO_MEMORY_INFO info{};
        adapter3->QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &info);
        if (info.CurrentUsage + kBuffer > info.Budget) break;    // past the budget it would be system memory
        auto r = make(kBuffer, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
        if (!r) break;
        memory.push_back(r);
    }
    if (memory.size() < 2) return std::printf("no video memory to test\n"), 2;
    const auto result = make(256, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
    const auto readback = make(256, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
    const auto zeros = make(256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);
    if (!result || !readback || !zeros) return 2;
    void* p = nullptr;
    zeros->Map(0, nullptr, &p);
    std::memset(p, 0, 256);
    std::printf("%ls: %.1f GB for %.0f minutes\n", about.Description, double(memory.size()) * double(kBuffer) / double(1ull << 30), minutes);
    std::fflush(stdout);

    uint64_t signalled = 0;
    const auto run = [&](auto&& record) {
        check(allocator->Reset(), "allocator");
        check(list->Reset(allocator.Get(), pipeline.Get()), "list");
        list->SetComputeRootSignature(root.Get());
        list->SetComputeRootUnorderedAccessView(1, result->GetGPUVirtualAddress());
        record();
        check(list->Close(), "list");
        ID3D12CommandList* lists[] = {list.Get()};
        queue->ExecuteCommandLists(1, lists);
        queue->Signal(fence.Get(), ++signalled);
        fence->SetEventOnCompletion(signalled, event);
        WaitForSingleObject(event, INFINITE);
        check(device->GetDeviceRemovedReason(), "the device was lost");
    };
    const auto barrier = [&] {
        D3D12_RESOURCE_BARRIER b{};
        b.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
        list->ResourceBarrier(1, &b);
    };
    const auto dispatch = [&](size_t where, uint32_t index, uint32_t seed, uint32_t verify) {
        constexpr uint32_t kGroups = uint32_t(kBuffer / 4 / kWordsAtOnce / kGroup);
        list->SetComputeRootUnorderedAccessView(0, memory[where]->GetGPUVirtualAddress());
        for (uint32_t at = 0; at < kGroups; at += 32768) {
            const uint32_t constants[4] = {at * kGroup * kWordsAtOnce, index, seed, verify};
            list->SetComputeRoot32BitConstants(2, 4, constants, 0);
            list->Dispatch(32768, 1, 1);
        }
    };
    const auto found = [&] {
        run([&] { list->CopyBufferRegion(readback.Get(), 0, result.Get(), 0, 256); });
        const uint32_t* r = nullptr;
        const D3D12_RANGE all{0, 256}, none{};
        readback->Map(0, &all, reinterpret_cast<void**>(const_cast<uint32_t**>(&r)));
        std::vector<uint32_t> copy(r, r + 64);
        readback->Unmap(0, &none);
        return copy;
    };
    // four words spoilt on purpose have to be found, and nothing else
    run([&] { list->CopyBufferRegion(result.Get(), 0, zeros.Get(), 0, 256); });
    run([&] { dispatch(0, 0, 4, 0); });
    run([&] { list->CopyBufferRegion(memory[0].Get(), kBuffer / 2 + 64, zeros.Get(), 0, 16); });
    run([&] { dispatch(0, 0, 4, 1); });
    if (found()[0] != 4) return std::printf("the test does not work: %u of 4 spoilt words found\n", found()[0]), 2;
    run([&] { list->CopyBufferRegion(result.Get(), 0, zeros.Get(), 0, 256); });

    const auto begin = std::chrono::steady_clock::now();
    const auto elapsed = [&] { return std::chrono::duration<double>(std::chrono::steady_clock::now() - begin).count(); };
    uint64_t moved = 0;
    uint32_t wrong = 0, pass = 0;
    double told = 0;
    std::vector<uint32_t> holds(memory.size());     // whose values a buffer has
    for (; elapsed() < minutes * 60; ++pass) {
        const uint32_t seed = pass * 0x10001u + 1u + pass;
        for (size_t i = 0; i < memory.size(); ++i) run([&] { dispatch(i, holds[i] = uint32_t(i), seed, 0); });
        // every buffer's values walk one buffer on, three times, checked on the way
        for (int step = 0; step < 3; ++step) {
            for (size_t i = memory.size() - 1; i > 0; --i) {
                run([&] { list->CopyBufferRegion(memory[i].Get(), 0, memory[i - 1].Get(), 0, kBuffer); });
                holds[i] = holds[i - 1];
            }
            for (int again = 0; again < 2; ++again)
                run([&] {
                    for (size_t i = 0; i < memory.size(); ++i) dispatch(i, holds[i], seed, 1);
                    barrier();
                });
            moved += kBuffer * memory.size() * 4;
        }
        moved += kBuffer * memory.size();
        const std::vector<uint32_t> r = found();
        const bool more = r[0] != wrong;
        if (more || elapsed() - told > 60) {
            told = elapsed();
            std::printf("%5.0f s, pass %u, %.1f TB: %u wrong words, %u wrong bits\n", told, pass + 1, double(moved) / 1e12, r[0], r[1]);
            for (uint32_t k = wrong; more && k < r[0] && k < 8; ++k) std::printf("    buffer of %u, word %08X: expected %08X, got %08X\n", r[4 + 4 * k], r[5 + 4 * k], r[6 + 4 * k], r[7 + 4 * k]);
            std::fflush(stdout);
        }
        wrong = r[0];
    }
    std::printf("%s: %u passes, %.1f TB, %u wrong words\n", wrong ? "THE MEMORY MAKES MISTAKES" : "no mistake", pass, double(moved) / 1e12, wrong);
    return wrong != 0;
}
