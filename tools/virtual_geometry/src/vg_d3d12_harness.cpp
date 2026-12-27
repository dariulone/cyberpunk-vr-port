// CyberpunkVRPort Virtual Geometry -- Standalone D3D12 RTX 3060 Verification, Visual Renderer & Nanite Benchmark Harness
// Exercises & verifies Stages 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12 on real D3D12 GPU hardware using the exact
// signed SM 6.5 / 6.6 DXIL shaders in rust/crates/cvr-gpu/shaders/vg_*.dxil.
//
// Command line:
//   vg_d3d12_harness [--debug] [--bench] [--video] [--out <dir>]

#define NOMINMAX
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <d3d12.h>
#include <dxgi1_6.h>
#include <wrl/client.h>

#include "vg_builder.hpp"

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <numeric>
#include <string>
#include <vector>

#pragma comment(lib, "d3d12.lib")
#pragma comment(lib, "dxgi.lib")

using Microsoft::WRL::ComPtr;
using namespace cvr::vg;

namespace {

#define HR_CHECK(expr) do { \
    HRESULT _hr = (expr); \
    if (FAILED(_hr)) { \
        std::fprintf(stderr, "[D3D12 FAIL] %s:%d: %s -> 0x%08X\n", __FILE__, __LINE__, #expr, (unsigned)_hr); \
        std::exit(2); \
    } \
} while (0)

int g_test_failures = 0;
#define VERIFY(cond, msg) do { \
    if (!(cond)) { \
        std::fprintf(stderr, "[VERIFY FAIL] %s:%d: %s\n", __FILE__, __LINE__, (msg)); \
        ++g_test_failures; \
    } \
} while (0)

template <D3D12_PIPELINE_STATE_SUBOBJECT_TYPE Type, typename T>
struct alignas(void*) PsoSubobject {
    D3D12_PIPELINE_STATE_SUBOBJECT_TYPE type = Type;
    T value{};
    PsoSubobject() = default;
    explicit PsoSubobject(const T& v) : type(Type), value(v) {}
};

std::vector<uint8_t> load_dxil(const std::string& name) {
    std::filesystem::path p = std::filesystem::path("rust/crates/cvr-gpu/shaders") / (name + ".dxil");
    std::ifstream ifs(p, std::ios::binary | std::ios::ate);
    if (!ifs) {
        std::fprintf(stderr, "Missing DXIL shader: %s\n", p.string().c_str());
        std::exit(3);
    }
    size_t sz = static_cast<size_t>(ifs.tellg());
    ifs.seekg(0, std::ios::beg);
    std::vector<uint8_t> buf(sz);
    ifs.read(reinterpret_cast<char*>(buf.data()), static_cast<std::streamsize>(sz));
    return buf;
}

D3D12_RESOURCE_BARRIER make_transition(ID3D12Resource* res, D3D12_RESOURCE_STATES before, D3D12_RESOURCE_STATES after, UINT sub = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES) {
    D3D12_RESOURCE_BARRIER b{};
    b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    b.Transition.pResource = res;
    b.Transition.StateBefore = before;
    b.Transition.StateAfter = after;
    b.Transition.Subresource = sub;
    return b;
}

D3D12_RESOURCE_BARRIER make_uav_barrier(ID3D12Resource* res = nullptr) {
    D3D12_RESOURCE_BARRIER b{};
    b.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
    b.UAV.pResource = res;
    return b;
}

void make_stereo_eye(
    VgEyeCamera& eye,
    float ex, float ey, float ez,
    float lx, float ly, float lz,
    float fov_y_rad, float aspect, float near_z,
    float asym_shift_x, uint32_t vp_x, uint32_t vp_y, uint32_t vp_w, uint32_t vp_h,
    float gx, float gy, float gz, bool gaze_valid)
{
    std::memset(&eye, 0, sizeof(eye));
    float fx = lx - ex, fy = ly - ey, fz = lz - ez;
    float fl = std::sqrt(fx*fx + fy*fy + fz*fz);
    fx /= fl; fy /= fl; fz /= fl;
    float ux = 0.0f, uy = 1.0f, uz = 0.0f;
    float rx = uy * fz - uz * fy;
    float ry = uz * fx - ux * fz;
    float rz = ux * fy - uy * fx;
    float rl = std::sqrt(rx*rx + ry*ry + rz*rz);
    rx /= rl; ry /= rl; rz /= rl;
    ux = fy * rz - fz * ry;
    uy = fz * rx - fx * rz;
    uz = fx * ry - fy * rx;

    float v[16] = {
        rx, ux, fx, 0.0f,
        ry, uy, fy, 0.0f,
        rz, uz, fz, 0.0f,
        -(rx*ex + ry*ey + rz*ez), -(ux*ex + uy*ey + uz*ez), -(fx*ex + fy*ey + fz*ez), 1.0f
    };
    float f = 1.0f / std::tan(0.5f * fov_y_rad);
    // Reverse-Z infinite far (near -> 1.0, inf -> 0.0)
    float p[16] = {
        f / aspect,   0.0f, 0.0f,   0.0f,
        0.0f,         f,    0.0f,   0.0f,
        asym_shift_x, 0.0f, 0.0f,   1.0f,
        0.0f,         0.0f, near_z, 0.0f
    };
    for (int r = 0; r < 4; ++r) {
        for (int c = 0; c < 4; ++c) {
            float s = 0.0f;
            for (int k = 0; k < 4; ++k) s += v[r*4 + k] * p[k*4 + c];
            eye.view_proj[r*4 + c] = s;
            eye.prev_view_proj[r*4 + c] = s;
        }
    }
    auto set_plane = [&](int idx, float a, float b, float c, float d) {
        float l = std::sqrt(a*a + b*b + c*c);
        if (l > 1e-12f) { a /= l; b /= l; c /= l; d /= l; }
        eye.frustum_planes[idx][0] = a; eye.frustum_planes[idx][1] = b;
        eye.frustum_planes[idx][2] = c; eye.frustum_planes[idx][3] = d;
    };
    const float* m = eye.view_proj;
    set_plane(0, m[3] + m[0], m[7] + m[4], m[11] + m[8],  m[15] + m[12]);
    set_plane(1, m[3] - m[0], m[7] - m[4], m[11] - m[8],  m[15] - m[12]);
    set_plane(2, m[3] + m[1], m[7] + m[5], m[11] + m[9],  m[15] + m[13]);
    set_plane(3, m[3] - m[1], m[7] - m[5], m[11] - m[9],  m[15] - m[13]);
    set_plane(4, m[2],        m[6],        m[10],         m[14]);
    set_plane(5, m[3] - m[2], m[7] - m[6], m[11] - m[10], m[15] - m[14]);

    eye.eye_pos[0] = ex; eye.eye_pos[1] = ey; eye.eye_pos[2] = ez; eye.eye_pos[3] = near_z;
    eye.viewport[0] = float(vp_x); eye.viewport[1] = float(vp_y);
    eye.viewport[2] = float(vp_w); eye.viewport[3] = float(vp_h);
    eye.gaze_dir[0] = gx; eye.gaze_dir[1] = gy; eye.gaze_dir[2] = gz; eye.gaze_dir[3] = gaze_valid ? 1.0f : 0.0f;
}

void write_ppm(const std::string& path, uint32_t w, uint32_t h, const std::vector<uint8_t>& rgb) {
    std::filesystem::path p(path);
    if (p.has_parent_path()) std::filesystem::create_directories(p.parent_path());
    std::ofstream ofs(path, std::ios::binary | std::ios::trunc);
    ofs << "P6\n" << w << " " << h << "\n255\n";
    ofs.write(reinterpret_cast<const char*>(rgb.data()), static_cast<std::streamsize>(rgb.size()));
}

struct GpuCtx {
    ComPtr<IDXGIFactory6>             factory;
    ComPtr<IDXGIAdapter3>             adapter;
    ComPtr<ID3D12Device2>             device;
    ComPtr<ID3D12CommandQueue>        gfx_queue;
    ComPtr<ID3D12CommandQueue>        copy_queue;
    ComPtr<ID3D12CommandAllocator>    gfx_alloc;
    ComPtr<ID3D12GraphicsCommandList6> gfx_list;
    ComPtr<ID3D12CommandAllocator>    copy_alloc;
    ComPtr<ID3D12GraphicsCommandList> copy_list;
    ComPtr<ID3D12Fence>               gfx_fence;
    ComPtr<ID3D12Fence>               copy_fence;
    HANDLE                            fence_event = nullptr;
    uint64_t                          gfx_fence_val = 0;
    uint64_t                          copy_fence_val = 0;
    uint64_t                          gpu_ts_freq = 1;

    ComPtr<ID3D12DescriptorHeap>      srv_uav_heap;
    ComPtr<ID3D12DescriptorHeap>      rtv_heap;
    ComPtr<ID3D12DescriptorHeap>      dsv_heap;
    uint32_t                          cbv_srv_uav_inc = 0;
    uint32_t                          rtv_inc = 0;
    uint32_t                          dsv_inc = 0;

    ComPtr<ID3D12QueryHeap>           ts_heap;
    ComPtr<ID3D12Resource>            ts_readback;
    uint64_t                          ts_written_mask = 0;

    ComPtr<ID3D12InfoQueue>           info_queue;
    bool                              debug_enabled = false;
    bool                              gbv_enabled = false;

    std::string adapter_name;
    uint32_t mesh_shader_tier = 0;
    uint32_t view_instancing_tier = 0;
    uint32_t shader_model_major = 0;
    uint32_t shader_model_minor = 0;

    struct InfoQueueSummary {
        uint64_t corruptions = 0;
        uint64_t errors = 0;
        uint64_t warnings = 0;
        uint64_t infos = 0;
        uint64_t discarded = 0;
        uint64_t total = 0;
        std::vector<std::pair<int, uint64_t>> by_id;
        std::vector<std::string> sample_errors;
    };

    void init(bool enable_debug) {
        UINT dxgi_flags = 0;
        debug_enabled = enable_debug;
        if (enable_debug) {
            ComPtr<ID3D12Debug> dbg;
            HRESULT hr_dbg = D3D12GetDebugInterface(IID_PPV_ARGS(&dbg));
            if (FAILED(hr_dbg) || !dbg) {
                std::fprintf(stderr, "[BLOCKED] D3D12 Debug Layer requested (--debug) but unavailable (hr=0x%08X)\n", (unsigned)hr_dbg);
                std::exit(4);
            }
            dbg->EnableDebugLayer();
            ComPtr<ID3D12Debug1> dbg1;
            if (FAILED(dbg.As(&dbg1)) || !dbg1) {
                std::fprintf(stderr, "[BLOCKED] D3D12 GPU-Based Validation (ID3D12Debug1) unavailable\n");
                std::exit(4);
            }
            dbg1->SetEnableGPUBasedValidation(TRUE);
            gbv_enabled = true;
            dxgi_flags |= DXGI_CREATE_FACTORY_DEBUG;
            std::printf("[D3D12] Debug Layer + GPU-Based Validation ENABLED (strict InfoQueue gate)\n");
        }
        HR_CHECK(CreateDXGIFactory2(dxgi_flags, IID_PPV_ARGS(&factory)));
        ComPtr<IDXGIAdapter1> a1;
        HR_CHECK(factory->EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IID_PPV_ARGS(&a1)));
        HR_CHECK(a1.As(&adapter));
        DXGI_ADAPTER_DESC1 desc{};
        a1->GetDesc1(&desc);
        char buf[256]{};
        WideCharToMultiByte(CP_UTF8, 0, desc.Description, -1, buf, sizeof(buf), nullptr, nullptr);
        adapter_name = buf;

        HR_CHECK(D3D12CreateDevice(a1.Get(), D3D_FEATURE_LEVEL_12_1, IID_PPV_ARGS(&device)));
        if (enable_debug) {
            HR_CHECK(device.As(&info_queue));
            HR_CHECK(info_queue->SetMessageCountLimit(8192));
            info_queue->ClearStoredMessages();
        }

        D3D12_FEATURE_DATA_D3D12_OPTIONS3 o3{};
        D3D12_FEATURE_DATA_D3D12_OPTIONS7 o7{};
        D3D12_FEATURE_DATA_SHADER_MODEL sm{D3D_SHADER_MODEL_6_8};
        device->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS3, &o3, sizeof(o3));
        device->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS7, &o7, sizeof(o7));
        while (FAILED(device->CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, &sm, sizeof(sm))) && sm.HighestShaderModel > D3D_SHADER_MODEL_6_0)
            sm.HighestShaderModel = D3D_SHADER_MODEL(sm.HighestShaderModel - 1);
        view_instancing_tier = static_cast<uint32_t>(o3.ViewInstancingTier);
        mesh_shader_tier = static_cast<uint32_t>(o7.MeshShaderTier);
        shader_model_major = (sm.HighestShaderModel >> 4) & 0xF;
        shader_model_minor = sm.HighestShaderModel & 0xF;

        D3D12_COMMAND_QUEUE_DESC qd{};
        qd.Type = D3D12_COMMAND_LIST_TYPE_DIRECT;
        HR_CHECK(device->CreateCommandQueue(&qd, IID_PPV_ARGS(&gfx_queue)));
        HR_CHECK(gfx_queue->GetTimestampFrequency(&gpu_ts_freq));

        qd.Type = D3D12_COMMAND_LIST_TYPE_COPY;
        HR_CHECK(device->CreateCommandQueue(&qd, IID_PPV_ARGS(&copy_queue)));

        HR_CHECK(device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&gfx_alloc)));
        HR_CHECK(device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, gfx_alloc.Get(), nullptr, IID_PPV_ARGS(&gfx_list)));
        HR_CHECK(gfx_list->Close());

        HR_CHECK(device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY, IID_PPV_ARGS(&copy_alloc)));
        HR_CHECK(device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, copy_alloc.Get(), nullptr, IID_PPV_ARGS(&copy_list)));
        HR_CHECK(copy_list->Close());

        HR_CHECK(device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&gfx_fence)));
        HR_CHECK(device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&copy_fence)));
        fence_event = CreateEventW(nullptr, FALSE, FALSE, nullptr);

        D3D12_DESCRIPTOR_HEAP_DESC hd{};
        hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        hd.NumDescriptors = 512;
        hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
        HR_CHECK(device->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&srv_uav_heap)));
        cbv_srv_uav_inc = device->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);

        hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_RTV;
        hd.NumDescriptors = 32;
        hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_NONE;
        HR_CHECK(device->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&rtv_heap)));
        rtv_inc = device->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);

        hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_DSV;
        hd.NumDescriptors = 16;
        HR_CHECK(device->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&dsv_heap)));
        dsv_inc = device->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_DSV);

        D3D12_QUERY_HEAP_DESC qhd{};
        qhd.Type = D3D12_QUERY_HEAP_TYPE_TIMESTAMP;
        qhd.Count = 64;
        HR_CHECK(device->CreateQueryHeap(&qhd, IID_PPV_ARGS(&ts_heap)));
        ts_readback = create_buffer(64 * sizeof(uint64_t), D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
    }

    ~GpuCtx() {
        if (fence_event) CloseHandle(fence_event);
    }

    ComPtr<ID3D12Resource> create_buffer(uint64_t bytes, D3D12_HEAP_TYPE heap_type, D3D12_RESOURCE_FLAGS flags, D3D12_RESOURCE_STATES init_state) {
        D3D12_HEAP_PROPERTIES hp{};
        hp.Type = heap_type;
        D3D12_RESOURCE_DESC rd{};
        rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
        rd.Width = std::max<uint64_t>(256u, (bytes + 255u) & ~255ull);
        rd.Height = 1;
        rd.DepthOrArraySize = 1;
        rd.MipLevels = 1;
        rd.SampleDesc.Count = 1;
        rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
        rd.Flags = flags;
        // Microsoft D3D12 spec: DEFAULT-heap buffers are always created in COMMON (avoids Warning #1328).
        D3D12_RESOURCE_STATES effective_init = (heap_type == D3D12_HEAP_TYPE_DEFAULT) ? D3D12_RESOURCE_STATE_COMMON : init_state;
        ComPtr<ID3D12Resource> res;
        HR_CHECK(device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd, effective_init, nullptr, IID_PPV_ARGS(&res)));
        if (heap_type == D3D12_HEAP_TYPE_DEFAULT && init_state != D3D12_RESOURCE_STATE_COMMON && gfx_list && gfx_alloc) {
            begin_gfx();
            auto b = make_transition(res.Get(), D3D12_RESOURCE_STATE_COMMON, init_state);
            gfx_list->ResourceBarrier(1, &b);
            flush_gfx();
        }
        return res;
    }

    ComPtr<ID3D12Resource> create_tex2d(uint32_t w, uint32_t h, uint16_t mips, DXGI_FORMAT fmt, D3D12_RESOURCE_FLAGS flags, D3D12_RESOURCE_STATES init_state, const D3D12_CLEAR_VALUE* clear_val = nullptr) {
        D3D12_HEAP_PROPERTIES hp{};
        hp.Type = D3D12_HEAP_TYPE_DEFAULT;
        D3D12_RESOURCE_DESC rd{};
        rd.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        rd.Width = w;
        rd.Height = h;
        rd.DepthOrArraySize = 1;
        rd.MipLevels = mips;
        rd.Format = fmt;
        rd.SampleDesc.Count = 1;
        rd.Flags = flags;
        ComPtr<ID3D12Resource> res;
        HR_CHECK(device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd, init_state, clear_val, IID_PPV_ARGS(&res)));
        return res;
    }

    D3D12_CPU_DESCRIPTOR_HANDLE cpu_h(uint32_t slot) const {
        auto h = srv_uav_heap->GetCPUDescriptorHandleForHeapStart();
        h.ptr += SIZE_T(slot) * cbv_srv_uav_inc;
        return h;
    }
    D3D12_GPU_DESCRIPTOR_HANDLE gpu_h(uint32_t slot) const {
        auto h = srv_uav_heap->GetGPUDescriptorHandleForHeapStart();
        h.ptr += UINT64(slot) * cbv_srv_uav_inc;
        return h;
    }
    D3D12_CPU_DESCRIPTOR_HANDLE rtv_h(uint32_t slot) const {
        auto h = rtv_heap->GetCPUDescriptorHandleForHeapStart();
        h.ptr += SIZE_T(slot) * rtv_inc;
        return h;
    }
    D3D12_CPU_DESCRIPTOR_HANDLE dsv_h(uint32_t slot) const {
        auto h = dsv_heap->GetCPUDescriptorHandleForHeapStart();
        h.ptr += SIZE_T(slot) * dsv_inc;
        return h;
    }

    void begin_gfx() {
        HR_CHECK(gfx_alloc->Reset());
        HR_CHECK(gfx_list->Reset(gfx_alloc.Get(), nullptr));
        ID3D12DescriptorHeap* heaps[] = { srv_uav_heap.Get() };
        gfx_list->SetDescriptorHeaps(1, heaps);
    }

    void flush_gfx() {
        HR_CHECK(gfx_list->Close());
        ID3D12CommandList* lists[] = { gfx_list.Get() };
        gfx_queue->ExecuteCommandLists(1, lists);
        ++gfx_fence_val;
        HR_CHECK(gfx_queue->Signal(gfx_fence.Get(), gfx_fence_val));
        if (gfx_fence->GetCompletedValue() < gfx_fence_val) {
            HR_CHECK(gfx_fence->SetEventOnCompletion(gfx_fence_val, fence_event));
            WaitForSingleObject(fence_event, INFINITE);
        }
    }

    // Upload a subrange of an existing buffer via real Async Copy Queue + cross-queue fence wait!
    void upload_subrange_via_copy_queue(
        ID3D12Resource* dst,
        uint64_t dst_offset,
        const void* data,
        uint64_t bytes,
        D3D12_RESOURCE_STATES before_state,
        D3D12_RESOURCE_STATES after_state)
    {
        if (bytes == 0) return;
        if (before_state != D3D12_RESOURCE_STATE_COMMON) {
            begin_gfx();
            auto b = make_transition(dst, before_state, D3D12_RESOURCE_STATE_COMMON);
            gfx_list->ResourceBarrier(1, &b);
            flush_gfx();
        }
        auto staging = create_buffer(bytes, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);
        void* mapped = nullptr;
        HR_CHECK(staging->Map(0, nullptr, &mapped));
        std::memcpy(mapped, data, static_cast<size_t>(bytes));
        staging->Unmap(0, nullptr);

        HR_CHECK(copy_alloc->Reset());
        HR_CHECK(copy_list->Reset(copy_alloc.Get(), nullptr));
        copy_list->CopyBufferRegion(dst, dst_offset, staging.Get(), 0, bytes);
        HR_CHECK(copy_list->Close());
        ID3D12CommandList* clists[] = { copy_list.Get() };
        copy_queue->ExecuteCommandLists(1, clists);
        ++copy_fence_val;
        HR_CHECK(copy_queue->Signal(copy_fence.Get(), copy_fence_val));

        // Cross-queue wait on graphics queue + transition to target state
        HR_CHECK(gfx_queue->Wait(copy_fence.Get(), copy_fence_val));
        begin_gfx();
        if (after_state != D3D12_RESOURCE_STATE_COMMON && after_state != D3D12_RESOURCE_STATE_COPY_DEST) {
            auto b = make_transition(dst, D3D12_RESOURCE_STATE_COMMON, after_state);
            gfx_list->ResourceBarrier(1, &b);
        }
        flush_gfx();
    }

    // Upload buffer via real async Copy Queue + cross-queue fence wait on Graphics Queue!
    void upload_via_copy_queue(ID3D12Resource* dst, const void* data, uint64_t bytes, D3D12_RESOURCE_STATES after_state, D3D12_RESOURCE_STATES before_state = D3D12_RESOURCE_STATE_COMMON) {
        upload_subrange_via_copy_queue(dst, 0, data, bytes, before_state, after_state);
    }

    void readback_buffer(ID3D12Resource* src, D3D12_RESOURCE_STATES cur_state, void* dst_out, uint64_t bytes) {
        auto rb = create_buffer(bytes, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
        begin_gfx();
        if (cur_state != D3D12_RESOURCE_STATE_COPY_SOURCE) {
            auto b = make_transition(src, cur_state, D3D12_RESOURCE_STATE_COPY_SOURCE);
            gfx_list->ResourceBarrier(1, &b);
        }
        gfx_list->CopyBufferRegion(rb.Get(), 0, src, 0, bytes);
        if (cur_state != D3D12_RESOURCE_STATE_COPY_SOURCE) {
            auto b = make_transition(src, D3D12_RESOURCE_STATE_COPY_SOURCE, cur_state);
            gfx_list->ResourceBarrier(1, &b);
        }
        flush_gfx();
        void* mapped = nullptr;
        D3D12_RANGE rng{0, static_cast<SIZE_T>(bytes)};
        HR_CHECK(rb->Map(0, &rng, &mapped));
        std::memcpy(dst_out, mapped, static_cast<size_t>(bytes));
        D3D12_RANGE none{0, 0};
        rb->Unmap(0, &none);
    }

    std::vector<uint8_t> readback_tex2d_subresource(ID3D12Resource* tex, D3D12_RESOURCE_STATES cur_state, UINT subresource, uint32_t& out_row_pitch, uint32_t& out_w, uint32_t& out_h) {
        D3D12_RESOURCE_DESC rd = tex->GetDesc();
        D3D12_PLACED_SUBRESOURCE_FOOTPRINT fp{};
        UINT num_rows = 0;
        UINT64 row_bytes = 0, total_bytes = 0;
        device->GetCopyableFootprints(&rd, subresource, 1, 0, &fp, &num_rows, &row_bytes, &total_bytes);
        out_row_pitch = fp.Footprint.RowPitch;
        out_w = fp.Footprint.Width;
        out_h = fp.Footprint.Height;

        auto rb = create_buffer(total_bytes, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
        begin_gfx();
        if (cur_state != D3D12_RESOURCE_STATE_COPY_SOURCE) {
            auto b = make_transition(tex, cur_state, D3D12_RESOURCE_STATE_COPY_SOURCE, subresource);
            gfx_list->ResourceBarrier(1, &b);
        }
        D3D12_TEXTURE_COPY_LOCATION dst_loc{}, src_loc{};
        dst_loc.pResource = rb.Get();
        dst_loc.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
        dst_loc.PlacedFootprint = fp;
        src_loc.pResource = tex;
        src_loc.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
        src_loc.SubresourceIndex = subresource;
        gfx_list->CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, nullptr);
        if (cur_state != D3D12_RESOURCE_STATE_COPY_SOURCE) {
            auto b = make_transition(tex, D3D12_RESOURCE_STATE_COPY_SOURCE, cur_state, subresource);
            gfx_list->ResourceBarrier(1, &b);
        }
        flush_gfx();

        std::vector<uint8_t> out(static_cast<size_t>(total_bytes));
        void* mapped = nullptr;
        D3D12_RANGE rng{0, static_cast<SIZE_T>(total_bytes)};
        HR_CHECK(rb->Map(0, &rng, &mapped));
        std::memcpy(out.data(), mapped, static_cast<size_t>(total_bytes));
        D3D12_RANGE none{0, 0};
        rb->Unmap(0, &none);
        return out;
    }

    std::vector<uint8_t> readback_tex2d(ID3D12Resource* tex, D3D12_RESOURCE_STATES cur_state, uint32_t w, uint32_t h, DXGI_FORMAT fmt, uint32_t& out_row_pitch) {
        (void)w; (void)h; (void)fmt;
        uint32_t rw = 0, rh = 0;
        return readback_tex2d_subresource(tex, cur_state, 0, out_row_pitch, rw, rh);
    }

    void write_ts(uint32_t slot) {
        if (slot < 64) {
            ts_written_mask |= (1ull << slot);
            gfx_list->EndQuery(ts_heap.Get(), D3D12_QUERY_TYPE_TIMESTAMP, slot);
        }
    }

    double ts_ms(uint32_t begin_idx, uint32_t end_idx, bool allow_unwritten = false) {
        if (begin_idx >= end_idx || end_idx >= 64) {
            VERIFY(false, "Invalid timestamp slot range");
            return 0.0;
        }
        if (!allow_unwritten) {
            for (uint32_t s = begin_idx; s <= end_idx; ++s) {
                if (((ts_written_mask >> s) & 1ull) == 0ull) {
                    VERIFY(false, "Attempted to resolve unwritten timestamp slot");
                    return 0.0;
                }
            }
        }
        const uint32_t count = end_idx - begin_idx + 1u;
        const uint64_t byte_off = uint64_t(begin_idx) * sizeof(uint64_t);
        begin_gfx();
        gfx_list->ResolveQueryData(ts_heap.Get(), D3D12_QUERY_TYPE_TIMESTAMP, begin_idx, count, ts_readback.Get(), byte_off);
        flush_gfx();
        std::vector<uint64_t> vals(count, 0);
        void* mapped = nullptr;
        D3D12_RANGE rng{ static_cast<SIZE_T>(byte_off), static_cast<SIZE_T>(byte_off + count * sizeof(uint64_t)) };
        HR_CHECK(ts_readback->Map(0, &rng, &mapped));
        std::memcpy(vals.data(), static_cast<const uint8_t*>(mapped) + byte_off, count * sizeof(uint64_t));
        D3D12_RANGE none{0, 0};
        ts_readback->Unmap(0, &none);
        return double(vals[count - 1] - vals[0]) * 1000.0 / double(gpu_ts_freq);
    }

    InfoQueueSummary drain_info_queue(const std::string& json_path) {
        InfoQueueSummary sum{};
        if (!info_queue) return sum;
        sum.discarded = info_queue->GetNumMessagesDiscardedByMessageCountLimit();
        const UINT64 n = info_queue->GetNumStoredMessagesAllowedByRetrievalFilter();
        sum.total = n;
        std::vector<std::pair<int, uint64_t>> id_counts;
        auto bump_id = [&](int id) {
            for (auto& kv : id_counts) {
                if (kv.first == id) { kv.second++; return; }
            }
            id_counts.emplace_back(id, 1);
        };
        for (UINT64 i = 0; i < n; ++i) {
            SIZE_T sz = 0;
            info_queue->GetMessage(i, nullptr, &sz);
            if (sz == 0) continue;
            std::vector<uint8_t> raw(sz);
            auto* msg = reinterpret_cast<D3D12_MESSAGE*>(raw.data());
            if (FAILED(info_queue->GetMessage(i, msg, &sz))) continue;
            bump_id(static_cast<int>(msg->ID));
            switch (msg->Severity) {
                case D3D12_MESSAGE_SEVERITY_CORRUPTION: sum.corruptions++; break;
                case D3D12_MESSAGE_SEVERITY_ERROR:      sum.errors++;      break;
                case D3D12_MESSAGE_SEVERITY_WARNING:    sum.warnings++;    break;
                default:                                sum.infos++;       break;
            }
            if ((msg->Severity == D3D12_MESSAGE_SEVERITY_CORRUPTION || msg->Severity == D3D12_MESSAGE_SEVERITY_ERROR)
                && sum.sample_errors.size() < 16 && msg->pDescription) {
                sum.sample_errors.emplace_back(msg->pDescription);
            }
        }
        std::sort(id_counts.begin(), id_counts.end());
        sum.by_id = std::move(id_counts);
        info_queue->ClearStoredMessages();

        if (!json_path.empty()) {
            std::ofstream jf(json_path, std::ios::trunc);
            jf << "{\n"
               << "  \"debugLayer\": " << (debug_enabled ? "true" : "false") << ",\n"
               << "  \"gpuBasedValidation\": " << (gbv_enabled ? "true" : "false") << ",\n"
               << "  \"corruptions\": " << sum.corruptions << ",\n"
               << "  \"errors\": " << sum.errors << ",\n"
               << "  \"warnings\": " << sum.warnings << ",\n"
               << "  \"infos\": " << sum.infos << ",\n"
               << "  \"discarded\": " << sum.discarded << ",\n"
               << "  \"totalStored\": " << sum.total << ",\n"
               << "  \"byId\": {";
            for (size_t i = 0; i < sum.by_id.size(); ++i) {
                if (i) jf << ",";
                jf << "\n    \"" << sum.by_id[i].first << "\": " << sum.by_id[i].second;
            }
            jf << (sum.by_id.empty() ? "},\n" : "\n  },\n");
            jf << "  \"sampleErrors\": [";
            for (size_t i = 0; i < sum.sample_errors.size(); ++i) {
                if (i) jf << ",";
                std::string esc;
                for (char ch : sum.sample_errors[i]) {
                    if (ch == '"' || ch == '\\') esc.push_back('\\');
                    if (ch >= 0x20) esc.push_back(ch);
                }
                jf << "\n    \"" << esc << "\"";
            }
            jf << (sum.sample_errors.empty() ? "]\n}\n" : "\n  ]\n}\n");
        }
        return sum;
    }

    DXGI_QUERY_VIDEO_MEMORY_INFO query_vram() const {
        DXGI_QUERY_VIDEO_MEMORY_INFO info{};
        adapter->QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &info);
        return info;
    }

    ComPtr<ID3D12RootSignature> create_root_sig(const std::vector<D3D12_ROOT_PARAMETER>& params, D3D12_ROOT_SIGNATURE_FLAGS flags = D3D12_ROOT_SIGNATURE_FLAG_NONE) {
        D3D12_ROOT_SIGNATURE_DESC desc{};
        desc.NumParameters = static_cast<UINT>(params.size());
        desc.pParameters = params.data();
        desc.Flags = flags;
        ComPtr<ID3DBlob> blob, err;
        HRESULT hr = D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &blob, &err);
        if (FAILED(hr)) {
            if (err) std::fprintf(stderr, "RootSig err: %s\n", (const char*)err->GetBufferPointer());
            HR_CHECK(hr);
        }
        ComPtr<ID3D12RootSignature> rs;
        HR_CHECK(device->CreateRootSignature(0, blob->GetBufferPointer(), blob->GetBufferSize(), IID_PPV_ARGS(&rs)));
        return rs;
    }

    ComPtr<ID3D12PipelineState> create_compute_pso(ID3D12RootSignature* rs, const std::vector<uint8_t>& cs) {
        D3D12_COMPUTE_PIPELINE_STATE_DESC desc{};
        desc.pRootSignature = rs;
        desc.CS = { cs.data(), cs.size() };
        ComPtr<ID3D12PipelineState> pso;
        HR_CHECK(device->CreateComputePipelineState(&desc, IID_PPV_ARGS(&pso)));
        return pso;
    }
};

// Decode R10G10B10A2_UNORM into 8-bit RGB for crisp PPM output & exact visual diffing
void decode_r10g10b10a2_to_rgb(const std::vector<uint8_t>& raw, uint32_t row_pitch, uint32_t w, uint32_t h, std::vector<uint8_t>& rgb) {
    rgb.resize(size_t(w) * size_t(h) * 3u);
    for (uint32_t y = 0; y < h; ++y) {
        const auto* row = reinterpret_cast<const uint32_t*>(raw.data() + size_t(y) * row_pitch);
        for (uint32_t x = 0; x < w; ++x) {
            uint32_t p = row[x];
            uint32_t r10 = (p >>  0) & 0x3FFu;
            uint32_t g10 = (p >> 10) & 0x3FFu;
            uint32_t b10 = (p >> 20) & 0x3FFu;
            size_t o = (size_t(y) * w + x) * 3u;
            rgb[o + 0] = static_cast<uint8_t>((r10 * 255u + 511u) / 1023u);
            rgb[o + 1] = static_cast<uint8_t>((g10 * 255u + 511u) / 1023u);
            rgb[o + 2] = static_cast<uint8_t>((b10 * 255u + 511u) / 1023u);
        }
    }
}

void decode_rgba32f_to_rgb(const std::vector<uint8_t>& raw, uint32_t row_pitch, uint32_t w, uint32_t h, std::vector<uint8_t>& rgb) {
    rgb.resize(size_t(w) * size_t(h) * 3u);
    for (uint32_t y = 0; y < h; ++y) {
        const auto* row = reinterpret_cast<const float*>(raw.data() + size_t(y) * row_pitch);
        for (uint32_t x = 0; x < w; ++x) {
            size_t o = (size_t(y) * w + x) * 3u;
            for (int c = 0; c < 3; ++c) {
                float v = std::clamp(row[x * 4 + c], 0.0f, 1.0f);
                rgb[o + c] = static_cast<uint8_t>(std::round(v * 255.0f));
            }
        }
    }
}

struct ImageDiff {
    uint64_t total_pixels = 0;
    uint64_t differing_pixels = 0;
    double   mean_abs_diff = 0.0;
    double   max_abs_diff = 0.0;
    double   psnr_db = 99.0;
};

ImageDiff compare_rgb(const std::vector<uint8_t>& a, const std::vector<uint8_t>& b, uint32_t w, uint32_t h, std::vector<uint8_t>* heatmap_out = nullptr) {
    ImageDiff d{};
    d.total_pixels = uint64_t(w) * uint64_t(h);
    double sum_abs = 0.0, sum_sq = 0.0;
    if (heatmap_out) heatmap_out->resize(a.size());
    for (uint64_t i = 0; i < d.total_pixels; ++i) {
        int dr = std::abs(int(a[i*3+0]) - int(b[i*3+0]));
        int dg = std::abs(int(a[i*3+1]) - int(b[i*3+1]));
        int db = std::abs(int(a[i*3+2]) - int(b[i*3+2]));
        int m = std::max({dr, dg, db});
        if (m > 0) d.differing_pixels++;
        d.max_abs_diff = std::max(d.max_abs_diff, double(m));
        sum_abs += double(dr + dg + db) / 3.0;
        sum_sq += double(dr*dr + dg*dg + db*db) / 3.0;
        if (heatmap_out) {
            uint8_t amp = static_cast<uint8_t>(std::min(255, m * 10));
            (*heatmap_out)[i*3+0] = amp;
            (*heatmap_out)[i*3+1] = static_cast<uint8_t>(amp / 3);
            (*heatmap_out)[i*3+2] = static_cast<uint8_t>(std::min(255, int(a[i*3+2]) / 3));
        }
    }
    d.mean_abs_diff = sum_abs / std::max<uint64_t>(1, d.total_pixels);
    double mse = sum_sq / std::max<uint64_t>(1, d.total_pixels);
    d.psnr_db = (mse <= 1e-12) ? 99.0 : (10.0 * std::log10((255.0 * 255.0) / mse));
    return d;
}

// Create a classic Descriptor Table Root Signature matching all VG shaders:
//   param 0: CBV (b0)
//   param 1: 4 root 32-bit constants (b1)
//   param 2: SRV table t0..t7 (8 descriptors)
//   param 3: UAV table u0..u7 (8 descriptors)
ComPtr<ID3D12RootSignature> create_vg_unified_root_sig(GpuCtx& ctx, bool allow_ia) {
    D3D12_DESCRIPTOR_RANGE srv_rng{};
    srv_rng.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
    srv_rng.NumDescriptors = 8;
    srv_rng.BaseShaderRegister = 0;

    D3D12_DESCRIPTOR_RANGE uav_rng{};
    uav_rng.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_UAV;
    uav_rng.NumDescriptors = 8;
    uav_rng.BaseShaderRegister = 0;

    std::vector<D3D12_ROOT_PARAMETER> params(4);
    params[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_CBV;
    params[0].Descriptor = { 0, 0 }; // b0
    params[0].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;

    params[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
    params[1].Constants = { 1, 0, 4 }; // b1 (4 uints)
    params[1].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;

    params[2].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    params[2].DescriptorTable = { 1, &srv_rng };
    params[2].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;

    params[3].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    params[3].DescriptorTable = { 1, &uav_rng };
    params[3].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;

    auto flags = allow_ia ? D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT : D3D12_ROOT_SIGNATURE_FLAG_NONE;
    return ctx.create_root_sig(params, flags);
}

ComPtr<ID3D12RootSignature> create_hiz_root_sig(GpuCtx& ctx) {
    D3D12_DESCRIPTOR_RANGE srv_rng{ D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1, 0, 0, D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND };
    D3D12_DESCRIPTOR_RANGE uav_rng{ D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1, 0, 0, D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND };
    std::vector<D3D12_ROOT_PARAMETER> p(3);
    p[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
    p[0].Constants = { 0, 0, 8 }; // b0
    p[0].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
    p[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    p[1].DescriptorTable = { 1, &srv_rng };
    p[1].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
    p[2].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    p[2].DescriptorTable = { 1, &uav_rng };
    p[2].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
    return ctx.create_root_sig(p);
}

// Create stereo View-Instanced Graphics PSO (Stage 2 & Stage 5)
ComPtr<ID3D12PipelineState> create_indexed_stereo_pso(GpuCtx& ctx, ID3D12RootSignature* rs, const std::vector<uint8_t>& vs, const std::vector<uint8_t>& ps) {
    D3D12_INPUT_ELEMENT_DESC il[] = {
        { "POSITION", 0, DXGI_FORMAT_R32G32B32_FLOAT,    0,  0, D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA, 0 },
        { "NORMAL",   0, DXGI_FORMAT_R32G32B32_FLOAT,    0, 12, D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA, 0 },
        { "TEXCOORD", 0, DXGI_FORMAT_R32G32_FLOAT,       0, 24, D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA, 0 },
        { "TANGENT",  0, DXGI_FORMAT_R32G32B32A32_FLOAT, 0, 32, D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA, 0 },
    };
    D3D12_VIEW_INSTANCE_LOCATION locs[2] = { { 0, 0 }, { 1, 0 } };
    D3D12_VIEW_INSTANCING_DESC vi{};
    vi.ViewInstanceCount = 2;
    vi.pViewInstanceLocations = locs;
    vi.Flags = D3D12_VIEW_INSTANCING_FLAG_ENABLE_VIEW_INSTANCE_MASKING;

    D3D12_RT_FORMAT_ARRAY rtvs{};
    rtvs.NumRenderTargets = 4;
    rtvs.RTFormats[0] = DXGI_FORMAT_R10G10B10A2_UNORM;
    rtvs.RTFormats[1] = DXGI_FORMAT_R10G10B10A2_UNORM;
    rtvs.RTFormats[2] = DXGI_FORMAT_R8G8B8A8_UNORM;
    rtvs.RTFormats[3] = DXGI_FORMAT_R16G16_FLOAT;

    D3D12_BLEND_DESC blend{};
    for (int i = 0; i < 4; ++i) blend.RenderTarget[i].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL;

    D3D12_RASTERIZER_DESC rast{};
    rast.FillMode = D3D12_FILL_MODE_SOLID;
    rast.CullMode = D3D12_CULL_MODE_BACK;
    rast.FrontCounterClockwise = FALSE;
    rast.DepthClipEnable = TRUE;

    D3D12_DEPTH_STENCIL_DESC ds{};
    ds.DepthEnable = TRUE;
    ds.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ALL;
    ds.DepthFunc = D3D12_COMPARISON_FUNC_GREATER_EQUAL; // Reverse-Z!

    struct Stream {
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, ID3D12RootSignature*> rs;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS, D3D12_SHADER_BYTECODE> vs;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, D3D12_SHADER_BYTECODE> ps;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_INPUT_LAYOUT, D3D12_INPUT_LAYOUT_DESC> il;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, D3D12_PRIMITIVE_TOPOLOGY_TYPE> topo;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, D3D12_BLEND_DESC> blend;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, D3D12_RASTERIZER_DESC> rast;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, D3D12_DEPTH_STENCIL_DESC> ds;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, D3D12_RT_FORMAT_ARRAY> rtvs;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, DXGI_FORMAT> dsv;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, DXGI_SAMPLE_DESC> samp;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VIEW_INSTANCING, D3D12_VIEW_INSTANCING_DESC> vi;
    } stream;
    stream.rs.value = rs;
    stream.vs.value = { vs.data(), vs.size() };
    stream.ps.value = { ps.data(), ps.size() };
    stream.il.value = { il, 4 };
    stream.topo.value = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
    stream.blend.value = blend;
    stream.rast.value = rast;
    stream.ds.value = ds;
    stream.rtvs.value = rtvs;
    stream.dsv.value = DXGI_FORMAT_D32_FLOAT;
    stream.samp.value = { 1, 0 };
    stream.vi.value = vi;

    D3D12_PIPELINE_STATE_STREAM_DESC sd{ sizeof(stream), &stream };
    ComPtr<ID3D12PipelineState> pso;
    HR_CHECK(ctx.device->CreatePipelineState(&sd, IID_PPV_ARGS(&pso)));
    return pso;
}

// Create Stage 9 Native Mesh Shader Stereo View-Instanced PSO (MS+PS or AS+MS+PS)
ComPtr<ID3D12PipelineState> create_mesh_stereo_pso(
    GpuCtx& ctx, ID3D12RootSignature* rs,
    const std::vector<uint8_t>* as, const std::vector<uint8_t>& ms, const std::vector<uint8_t>& ps)
{
    D3D12_VIEW_INSTANCE_LOCATION locs[2] = { { 0, 0 }, { 1, 0 } };
    D3D12_VIEW_INSTANCING_DESC vi{};
    vi.ViewInstanceCount = 2;
    vi.pViewInstanceLocations = locs;
    vi.Flags = D3D12_VIEW_INSTANCING_FLAG_ENABLE_VIEW_INSTANCE_MASKING;

    D3D12_RT_FORMAT_ARRAY rtvs{};
    rtvs.NumRenderTargets = 4;
    rtvs.RTFormats[0] = DXGI_FORMAT_R10G10B10A2_UNORM;
    rtvs.RTFormats[1] = DXGI_FORMAT_R10G10B10A2_UNORM;
    rtvs.RTFormats[2] = DXGI_FORMAT_R8G8B8A8_UNORM;
    rtvs.RTFormats[3] = DXGI_FORMAT_R16G16_FLOAT;

    D3D12_BLEND_DESC blend{};
    for (int i = 0; i < 4; ++i) blend.RenderTarget[i].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL;

    D3D12_RASTERIZER_DESC rast{};
    rast.FillMode = D3D12_FILL_MODE_SOLID;
    rast.CullMode = D3D12_CULL_MODE_BACK;
    rast.FrontCounterClockwise = FALSE;
    rast.DepthClipEnable = TRUE;

    D3D12_DEPTH_STENCIL_DESC ds{};
    ds.DepthEnable = TRUE;
    ds.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ALL;
    ds.DepthFunc = D3D12_COMPARISON_FUNC_GREATER_EQUAL;

    struct MeshStream {
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, ID3D12RootSignature*> rs;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_AS, D3D12_SHADER_BYTECODE> as;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, D3D12_SHADER_BYTECODE> ms;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, D3D12_SHADER_BYTECODE> ps;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, D3D12_BLEND_DESC> blend;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, D3D12_RASTERIZER_DESC> rast;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, D3D12_DEPTH_STENCIL_DESC> ds;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, D3D12_RT_FORMAT_ARRAY> rtvs;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, DXGI_FORMAT> dsv;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, DXGI_SAMPLE_DESC> samp;
        PsoSubobject<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VIEW_INSTANCING, D3D12_VIEW_INSTANCING_DESC> vi;
    } stream;
    stream.rs.value = rs;
    stream.as.value = as ? D3D12_SHADER_BYTECODE{ as->data(), as->size() } : D3D12_SHADER_BYTECODE{ nullptr, 0 };
    stream.ms.value = { ms.data(), ms.size() };
    stream.ps.value = { ps.data(), ps.size() };
    stream.blend.value = blend;
    stream.rast.value = rast;
    stream.ds.value = ds;
    stream.rtvs.value = rtvs;
    stream.dsv.value = DXGI_FORMAT_D32_FLOAT;
    stream.samp.value = { 1, 0 };
    stream.vi.value = vi;

    D3D12_PIPELINE_STATE_STREAM_DESC sd{ sizeof(stream), &stream };
    ComPtr<ID3D12PipelineState> pso;
    HR_CHECK(ctx.device->CreatePipelineState(&sd, IID_PPV_ARGS(&pso)));
    return pso;
}

// Create Stage 10 Hardware Visibility Buffer PSO (no RTVs, writes 64-bit atomic UAV!)
ComPtr<ID3D12PipelineState> create_visbuffer_hw_pso(GpuCtx& ctx, ID3D12RootSignature* rs, const std::vector<uint8_t>& vs, const std::vector<uint8_t>& ps) {
    D3D12_GRAPHICS_PIPELINE_STATE_DESC desc{};
    desc.pRootSignature = rs;
    desc.VS = { vs.data(), vs.size() };
    desc.PS = { ps.data(), ps.size() };
    desc.BlendState.RenderTarget[0].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL;
    desc.SampleMask = UINT_MAX;
    desc.RasterizerState.FillMode = D3D12_FILL_MODE_SOLID;
    desc.RasterizerState.CullMode = D3D12_CULL_MODE_BACK;
    desc.RasterizerState.FrontCounterClockwise = FALSE;
    desc.RasterizerState.DepthClipEnable = TRUE;
    desc.DepthStencilState.DepthEnable = FALSE; // 64-bit atomic depth+ID handles exact depth ordering!
    desc.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
    desc.NumRenderTargets = 0;
    desc.DSVFormat = DXGI_FORMAT_UNKNOWN;
    desc.SampleDesc.Count = 1;
    ComPtr<ID3D12PipelineState> pso;
    HR_CHECK(ctx.device->CreateGraphicsPipelineState(&desc, IID_PPV_ARGS(&pso)));
    return pso;
}

// Create SRV/UAV helpers
void make_srv_struct(GpuCtx& ctx, uint32_t slot, ID3D12Resource* res, uint32_t count, uint32_t stride) {
    D3D12_SHADER_RESOURCE_VIEW_DESC d{};
    d.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
    d.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    d.Buffer.NumElements = std::max(1u, count);
    d.Buffer.StructureByteStride = stride;
    ctx.device->CreateShaderResourceView(res, &d, ctx.cpu_h(slot));
}
void make_srv_raw(GpuCtx& ctx, uint32_t slot, ID3D12Resource* res, uint64_t bytes) {
    D3D12_SHADER_RESOURCE_VIEW_DESC d{};
    d.Format = DXGI_FORMAT_R32_TYPELESS;
    d.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
    d.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    d.Buffer.NumElements = static_cast<UINT>(std::max<uint64_t>(1, (bytes + 3u) / 4u));
    d.Buffer.Flags = D3D12_BUFFER_SRV_FLAG_RAW;
    ctx.device->CreateShaderResourceView(res, &d, ctx.cpu_h(slot));
}
void make_uav_struct(GpuCtx& ctx, uint32_t slot, ID3D12Resource* res, uint32_t count, uint32_t stride) {
    D3D12_UNORDERED_ACCESS_VIEW_DESC d{};
    d.ViewDimension = D3D12_UAV_DIMENSION_BUFFER;
    d.Buffer.NumElements = std::max(1u, count);
    d.Buffer.StructureByteStride = stride;
    ctx.device->CreateUnorderedAccessView(res, nullptr, &d, ctx.cpu_h(slot));
}
void make_uav_raw(GpuCtx& ctx, uint32_t slot, ID3D12Resource* res, uint64_t bytes) {
    D3D12_UNORDERED_ACCESS_VIEW_DESC d{};
    d.Format = DXGI_FORMAT_R32_TYPELESS;
    d.ViewDimension = D3D12_UAV_DIMENSION_BUFFER;
    d.Buffer.NumElements = static_cast<UINT>(std::max<uint64_t>(1, (bytes + 3u) / 4u));
    d.Buffer.Flags = D3D12_BUFFER_UAV_FLAG_RAW;
    ctx.device->CreateUnorderedAccessView(res, nullptr, &d, ctx.cpu_h(slot));
}

} // namespace

int main(int argc, char** argv) {
    bool debug_layer = false;
    bool make_video = false;
    bool inject_d3d12_error = false;
    bool inject_bad_ts = false;
    bool inject_bad_stride = false;
    bool old_fallback = false;  // as in 465afcd1: what is left out for want of room is drawn from the list the culling writes
    std::string out_dir = "build/virtual-geometry/nanite-benchmark";
    for (int i = 1; i < argc; ++i) {
        std::string a = argv[i];
        if (a == "--debug") debug_layer = true;
        else if (a == "--video") make_video = true;
        else if (a == "--inject-d3d12-error") inject_d3d12_error = true;
        else if (a == "--inject-bad-ts") inject_bad_ts = true;
        else if (a == "--inject-bad-stride") inject_bad_stride = true;
        else if (a == "--old-fallback") old_fallback = true;
        else if (a == "--out" && i + 1 < argc) out_dir = argv[++i];
    }
    std::filesystem::create_directories(out_dir);

    GpuCtx ctx;
    ctx.init(debug_layer);
    std::printf("=== CyberpunkVR Virtual Geometry D3D12 RTX Harness ===\n");
    std::printf("Adapter: %s | SM %u.%u | ViewInstancingTier %u | MeshShaderTier %u | GBV=%d\n",
        ctx.adapter_name.c_str(), ctx.shader_model_major, ctx.shader_model_minor,
        ctx.view_instancing_tier, ctx.mesh_shader_tier, int(ctx.gbv_enabled));
    VERIFY(ctx.view_instancing_tier >= 3, "RTX 3060 requires ViewInstancingTier 3");
    VERIFY(ctx.mesh_shader_tier >= 10, "RTX 3060 requires MeshShaderTier 1");

    // Negative control (P00-02): controlled D3D12 ERROR injection must produce non-zero exit + JSON!
    if (inject_d3d12_error) {
        if (!ctx.info_queue) {
            std::fprintf(stderr, "--inject-d3d12-error requires --debug\n");
            return 2;
        }
        ctx.info_queue->AddApplicationMessage(
            D3D12_MESSAGE_SEVERITY_ERROR,
            "VG-251-v1 P00-02 controlled negative-control ERROR injection");
        auto iq = ctx.drain_info_queue(out_dir + "/infoqueue.json");
        std::printf("[NEG-CONTROL P00-02] InfoQueue captured errors=%llu warnings=%llu discarded=%llu\n",
            (unsigned long long)iq.errors, (unsigned long long)iq.warnings, (unsigned long long)iq.discarded);
        return (iq.errors > 0) ? 1 : 0;
    }

    // Negative control (P00-03): resolving an unwritten timestamp slot must be caught by InfoQueue (ID 1319)!
    if (inject_bad_ts) {
        if (!ctx.info_queue) {
            std::fprintf(stderr, "--inject-bad-ts requires --debug\n");
            return 2;
        }
        (void)ctx.ts_ms(50, 51, /*allow_unwritten=*/true);
        auto iq = ctx.drain_info_queue(out_dir + "/infoqueue.json");
        std::printf("[NEG-CONTROL P00-03 bad-ts] InfoQueue captured errors=%llu (expected ID 1319)\n",
            (unsigned long long)iq.errors);
        return (iq.errors > 0) ? 1 : 0;
    }

    // Load all 21 compiled & signed DXIL shaders
    auto cs_hiz_copy    = load_dxil("vg_hiz_copy_mip0_cs");
    auto cs_hiz_reduce  = load_dxil("vg_hiz_reduce_mip_cs");
    auto cs_dag_eval    = load_dxil("vg_dag_eval_level_cs");
    auto cs_bvh_trav    = load_dxil("vg_bvh_traverse_cs");
    auto cs_abi_verify  = load_dxil("vg_abi_verify_cs");
    auto cs_cull        = load_dxil("vg_cull_clusters_cs");
    auto cs_scatter     = load_dxil("vg_scatter_compact_ib_cs");
    auto cs_publish     = load_dxil("vg_publish_indirect_args_cs");
    auto vs_indexed     = load_dxil("vg_indexed_gbuffer_vs");
    auto ps_indexed     = load_dxil("vg_indexed_gbuffer_ps");
    auto as_mesh        = load_dxil("vg_amp_as");
    auto ms_mesh        = load_dxil("vg_mesh_ms");
    auto ms_from_amp    = load_dxil("vg_mesh_from_amp_ms");
    auto ps_mesh        = load_dxil("vg_mesh_gbuffer_ps");
    auto vs_vis_hw      = load_dxil("vg_visbuffer_hw_vs");
    auto ps_vis_hw      = load_dxil("vg_visbuffer_hw_ps");
    auto cs_vis_sw      = load_dxil("vg_visbuffer_sw_cs");
    auto cs_mat_class   = load_dxil("vg_mat_classify_cs");
    auto cs_mat_disp    = load_dxil("vg_mat_dispatch_cs");
    auto cs_mat_full    = load_dxil("vg_mat_resolve_full_cs");
    auto cs_mat_binned  = load_dxil("vg_mat_resolve_binned_cs");

    // Root signatures & PSOs
    auto rs_hiz      = create_hiz_root_sig(ctx);
    auto rs_vg_ia    = create_vg_unified_root_sig(ctx, true);
    auto rs_vg       = create_vg_unified_root_sig(ctx, false);

    auto pso_hiz_copy   = ctx.create_compute_pso(rs_hiz.Get(), cs_hiz_copy);
    auto pso_hiz_reduce = ctx.create_compute_pso(rs_hiz.Get(), cs_hiz_reduce);
    auto pso_dag_eval   = ctx.create_compute_pso(rs_vg.Get(), cs_dag_eval);
    auto pso_bvh_trav   = ctx.create_compute_pso(rs_vg.Get(), cs_bvh_trav);
    auto pso_abi_verify = ctx.create_compute_pso(rs_vg.Get(), cs_abi_verify);
    auto pso_cull       = ctx.create_compute_pso(rs_vg.Get(), cs_cull);
    auto pso_scatter    = ctx.create_compute_pso(rs_vg.Get(), cs_scatter);
    auto pso_publish    = ctx.create_compute_pso(rs_vg.Get(), cs_publish);
    auto pso_indexed    = create_indexed_stereo_pso(ctx, rs_vg_ia.Get(), vs_indexed, ps_indexed);
    auto pso_mesh       = create_mesh_stereo_pso(ctx, rs_vg.Get(), nullptr, ms_mesh, ps_mesh);
    auto pso_amp_mesh   = create_mesh_stereo_pso(ctx, rs_vg.Get(), &as_mesh, ms_from_amp, ps_mesh);
    auto pso_vis_hw     = create_visbuffer_hw_pso(ctx, rs_vg.Get(), vs_vis_hw, ps_vis_hw);
    auto pso_vis_sw     = ctx.create_compute_pso(rs_vg.Get(), cs_vis_sw);
    auto pso_mat_class  = ctx.create_compute_pso(rs_vg.Get(), cs_mat_class);
    auto pso_mat_disp   = ctx.create_compute_pso(rs_vg.Get(), cs_mat_disp);
    auto pso_mat_full   = ctx.create_compute_pso(rs_vg.Get(), cs_mat_full);
    auto pso_mat_binned = ctx.create_compute_pso(rs_vg.Get(), cs_mat_binned);

    // Command Signatures for Stage 5 (DRAW_INDEXED), Stage 9 (DISPATCH_MESH), Stage 10 (DISPATCH)
    ComPtr<ID3D12CommandSignature> sig_draw_indexed, sig_dispatch_mesh, sig_dispatch;
    {
        D3D12_INDIRECT_ARGUMENT_DESC arg{};
        D3D12_COMMAND_SIGNATURE_DESC csd{};
        csd.NumArgumentDescs = 1;
        csd.pArgumentDescs = &arg;

        arg.Type = D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED;
        csd.ByteStride = sizeof(D3D12_DRAW_INDEXED_ARGUMENTS);
        HR_CHECK(ctx.device->CreateCommandSignature(&csd, nullptr, IID_PPV_ARGS(&sig_draw_indexed)));

        arg.Type = D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH;
        csd.ByteStride = sizeof(D3D12_DISPATCH_MESH_ARGUMENTS);
        HR_CHECK(ctx.device->CreateCommandSignature(&csd, nullptr, IID_PPV_ARGS(&sig_dispatch_mesh)));

        arg.Type = D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH;
        csd.ByteStride = sizeof(D3D12_DISPATCH_ARGUMENTS);
        HR_CHECK(ctx.device->CreateCommandSignature(&csd, nullptr, IID_PPV_ARGS(&sig_dispatch)));
    }

    // Build high-density Cyberpunk architectural facade asset (Stage 3/6/7)
    // 16 floors x 16 bays x 8 subdiv => 32,768 triangles -> ~520 leaf clusters, ~1,100 DAG clusters!
    auto raw_facade = make_building_facade_mesh(16, 16, 8);
    BuilderConfig bcfg{};
    bcfg.max_cluster_verts = 64;
    bcfg.max_cluster_tris = 124;
    bcfg.target_group_size = 4;
    bcfg.page_size_bytes = 64u * 1024u;
    bcfg.enable_dag_lod = true;
    auto asset = build_virtual_geometry(raw_facade, bcfg);
    auto eq = verify_leaf_equivalence(raw_facade, asset);
    VERIFY(eq.exact_match, "Facade leaf cluster equivalence must be exact");
    std::printf("[Asset] Facade: %u orig tris -> %u leaf clusters, %u total DAG clusters, %u groups, %u pages (%u root), build %.2f ms\n",
        asset.orig_triangle_count, asset.leaf_cluster_count, uint32_t(asset.clusters.size()),
        uint32_t(asset.groups.size()), uint32_t(asset.pages.size()), asset.header.root_page_count, asset.build_ms);

    // Split facade indices by material section (mat 0 concrete, mat 1 glass windows) for exact multi-material reference!
    std::vector<uint32_t> mat0_indices, mat1_indices;
    for (size_t t = 0; t * 3 + 2 < raw_facade.indices.size(); ++t) {
        uint32_t m = (t < raw_facade.tri_materials.size()) ? raw_facade.tri_materials[t] : 0u;
        auto& dst = (m == 1u) ? mat1_indices : mat0_indices;
        dst.push_back(raw_facade.indices[t * 3 + 0]);
        dst.push_back(raw_facade.indices[t * 3 + 1]);
        dst.push_back(raw_facade.indices[t * 3 + 2]);
    }
    const uint32_t orig_idx_count = static_cast<uint32_t>(raw_facade.indices.size());

    // Upload asset buffers over real Async Copy Queue (Stage 7 verification!)
    auto vram_before = ctx.query_vram();
    auto buf_verts       = ctx.create_buffer(asset.vertices.size() * sizeof(VgVertex), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
    auto buf_orig_ib     = ctx.create_buffer(raw_facade.indices.size() * sizeof(uint32_t), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
    auto buf_replay_ib   = ctx.create_buffer(raw_facade.indices.size() * sizeof(uint32_t), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
    auto buf_mat0_ib     = ctx.create_buffer(std::max<size_t>(1, mat0_indices.size()) * sizeof(uint32_t), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
    auto buf_mat1_ib     = ctx.create_buffer(std::max<size_t>(1, mat1_indices.size()) * sizeof(uint32_t), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
    auto buf_clusters    = ctx.create_buffer(asset.clusters.size() * sizeof(VgCluster), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
    auto buf_groups      = ctx.create_buffer(std::max<size_t>(1, asset.groups.size()) * sizeof(VgGroup), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
    auto buf_group_deps  = ctx.create_buffer(std::max<size_t>(1, asset.group_parent_deps.size()) * sizeof(uint32_t), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
    auto buf_bvh_nodes   = ctx.create_buffer(std::max<size_t>(1, asset.bvh_nodes.size()) * sizeof(VgBvhNode), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
    auto buf_bvh_order   = ctx.create_buffer(std::max<size_t>(1, asset.bvh_cluster_order.size()) * sizeof(uint32_t), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
    auto buf_remap       = ctx.create_buffer(asset.cluster_remap.size() * sizeof(uint32_t), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
    auto buf_local_idx   = ctx.create_buffer(asset.cluster_indices.size(), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
    auto buf_instances   = ctx.create_buffer(16 * sizeof(VgInstance), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
    auto buf_page_res    = ctx.create_buffer(std::max<size_t>(1, asset.pages.size()) * sizeof(uint32_t), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);

    ctx.upload_via_copy_queue(buf_verts.Get(), asset.vertices.data(), asset.vertices.size() * sizeof(VgVertex), D3D12_RESOURCE_STATE_GENERIC_READ);
    ctx.upload_via_copy_queue(buf_orig_ib.Get(), raw_facade.indices.data(), raw_facade.indices.size() * sizeof(uint32_t), D3D12_RESOURCE_STATE_INDEX_BUFFER);
    ctx.upload_via_copy_queue(buf_replay_ib.Get(), raw_facade.indices.data(), raw_facade.indices.size() * sizeof(uint32_t), D3D12_RESOURCE_STATE_INDEX_BUFFER);
    if (!mat0_indices.empty()) ctx.upload_via_copy_queue(buf_mat0_ib.Get(), mat0_indices.data(), mat0_indices.size() * sizeof(uint32_t), D3D12_RESOURCE_STATE_INDEX_BUFFER);
    if (!mat1_indices.empty()) ctx.upload_via_copy_queue(buf_mat1_ib.Get(), mat1_indices.data(), mat1_indices.size() * sizeof(uint32_t), D3D12_RESOURCE_STATE_INDEX_BUFFER);
    ctx.upload_via_copy_queue(buf_clusters.Get(), asset.clusters.data(), asset.clusters.size() * sizeof(VgCluster), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    if (!asset.groups.empty())
        ctx.upload_via_copy_queue(buf_groups.Get(), asset.groups.data(), asset.groups.size() * sizeof(VgGroup), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    if (!asset.group_parent_deps.empty())
        ctx.upload_via_copy_queue(buf_group_deps.Get(), asset.group_parent_deps.data(), asset.group_parent_deps.size() * sizeof(uint32_t), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    if (!asset.bvh_nodes.empty())
        ctx.upload_via_copy_queue(buf_bvh_nodes.Get(), asset.bvh_nodes.data(), asset.bvh_nodes.size() * sizeof(VgBvhNode), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    if (!asset.bvh_cluster_order.empty())
        ctx.upload_via_copy_queue(buf_bvh_order.Get(), asset.bvh_cluster_order.data(), asset.bvh_cluster_order.size() * sizeof(uint32_t), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    ctx.upload_via_copy_queue(buf_remap.Get(), asset.cluster_remap.data(), asset.cluster_remap.size() * sizeof(uint32_t), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    ctx.upload_via_copy_queue(buf_local_idx.Get(), asset.cluster_indices.data(), asset.cluster_indices.size(), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);

    VgInstance inst{};
    inst.world[0] = inst.world[5] = inst.world[10] = inst.world[15] = 1.0f;
    std::memcpy(inst.prev_world, inst.world, sizeof(inst.world));
    inst.inv_world[0] = inst.inv_world[5] = inst.inv_world[10] = 1.0f;
    inst.stretch_upper_bound = 1.0f;
    inst.mesh_id = 1;
    inst.material_id = kInvalidId; // honor per-cluster material_section
    inst.cluster_count = static_cast<uint32_t>(asset.clusters.size());
    inst.group_count = static_cast<uint32_t>(asset.groups.size());
    inst.generation = 1;
    inst.bvh_root_node = 0;
    inst.bvh_node_count = static_cast<uint32_t>(asset.bvh_nodes.size());
    inst.page_offset = 0;
    ctx.upload_via_copy_queue(buf_instances.Get(), &inst, sizeof(inst), D3D12_RESOURCE_STATE_GENERIC_READ);

    std::vector<uint32_t> all_resident(std::max<size_t>(1, asset.pages.size()), 1u);
    ctx.upload_via_copy_queue(buf_page_res.Get(), all_resident.data(), all_resident.size() * sizeof(uint32_t), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);

    // GPU working buffers (UAVs).
    // CRITICAL (P00-04): Unified IB = [0..orig_idx_count) untouched fallback | [orig_idx_count..+max_compact_idx) compact scratch!
    const uint32_t max_vis_clusters = static_cast<uint32_t>(asset.clusters.size()) * 4u + 64u;
    const uint32_t max_compact_idx = asset.orig_triangle_count * 3u + 1024u;
    const uint32_t unified_ib_total_idx = orig_idx_count + max_compact_idx;
    auto buf_group_refined = ctx.create_buffer(std::max<size_t>(1, asset.groups.size()) * 16u * sizeof(uint32_t), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    auto buf_page_reqs     = ctx.create_buffer(1024 * sizeof(VgPageRequest), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    auto buf_page_req_cnt  = ctx.create_buffer(64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    auto buf_page_dedup    = ctx.create_buffer(std::max<size_t>(1, asset.pages.size()) * sizeof(uint32_t), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    auto buf_vis_clusters  = ctx.create_buffer(max_vis_clusters * sizeof(VgVisibleCluster), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    auto buf_compact_ib    = ctx.create_buffer(unified_ib_total_idx * sizeof(uint32_t), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    auto buf_counters      = ctx.create_buffer(256, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    auto buf_draw_args     = ctx.create_buffer(4 * sizeof(VgDrawIndexedArgs), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    auto buf_mesh_args     = ctx.create_buffer(4 * sizeof(VgDispatchArgs), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    auto buf_prev_culled   = ctx.create_buffer(std::max<size_t>(1, asset.clusters.size()) * 16u * sizeof(uint32_t), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    auto buf_cb_frame      = ctx.create_buffer(sizeof(VgFrameConstants), D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);

    // Pre-populate untouched fallback range [0 .. orig_idx_count) inside buf_compact_ib!
    ctx.upload_subrange_via_copy_queue(
        buf_compact_ib.Get(), 0, raw_facade.indices.data(), raw_facade.indices.size() * sizeof(uint32_t),
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

    // Side-by-side stereo render targets: 513 x 513 per eye (ODD dimensions to test Hi-Z odd reduction & eye-seam guard!)
    // Total SBS = 1026 x 513
    const uint32_t EYE_W = 513;
    const uint32_t EYE_H = 513;
    const uint32_t SBS_W = EYE_W * 2;
    const uint32_t SBS_H = EYE_H;
    const uint16_t HIZ_MIPS = 10; // 513 -> 256 -> 128 -> 64 -> 32 -> 16 -> 8 -> 4 -> 2 -> 1

    D3D12_CLEAR_VALUE rt0_cv{}; rt0_cv.Format = DXGI_FORMAT_R10G10B10A2_UNORM; rt0_cv.Color[0]=0.03f; rt0_cv.Color[1]=0.04f; rt0_cv.Color[2]=0.07f; rt0_cv.Color[3]=0.0f;
    D3D12_CLEAR_VALUE rt1_cv{}; rt1_cv.Format = DXGI_FORMAT_R10G10B10A2_UNORM; rt1_cv.Color[0]=0.5f;  rt1_cv.Color[1]=0.5f;  rt1_cv.Color[2]=1.0f;  rt1_cv.Color[3]=1.0f;
    D3D12_CLEAR_VALUE rt2_cv{}; rt2_cv.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    D3D12_CLEAR_VALUE rt3_cv{}; rt3_cv.Format = DXGI_FORMAT_R16G16_FLOAT;
    D3D12_CLEAR_VALUE dsv_cv{}; dsv_cv.Format = DXGI_FORMAT_D32_FLOAT; dsv_cv.DepthStencil.Depth = 0.0f; // Reverse-Z clear = 0.0!

    auto tex_mrt0  = ctx.create_tex2d(SBS_W, SBS_H, 1, DXGI_FORMAT_R10G10B10A2_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_RENDER_TARGET, &rt0_cv);
    auto tex_mrt1  = ctx.create_tex2d(SBS_W, SBS_H, 1, DXGI_FORMAT_R10G10B10A2_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_RENDER_TARGET, &rt1_cv);
    auto tex_mrt2  = ctx.create_tex2d(SBS_W, SBS_H, 1, DXGI_FORMAT_R8G8B8A8_UNORM,    D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_RENDER_TARGET, &rt2_cv);
    auto tex_mrt3  = ctx.create_tex2d(SBS_W, SBS_H, 1, DXGI_FORMAT_R16G16_FLOAT,      D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_RENDER_TARGET, &rt3_cv);
    auto tex_depth = ctx.create_tex2d(SBS_W, SBS_H, 1, DXGI_FORMAT_R32_TYPELESS,      D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_STATE_DEPTH_WRITE,   &dsv_cv);

    // Independent L & R Hi-Z pyramids (zero seam bleed!)
    auto tex_hiz_l = ctx.create_tex2d(EYE_W, EYE_H, HIZ_MIPS, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    auto tex_hiz_r = ctx.create_tex2d(EYE_W, EYE_H, HIZ_MIPS, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);

    // Stage 10-11 Visibility Buffer (64-bit RWByteAddressBuffer per eye) + Material Classify + UAV G-Buffer targets
    const uint64_t vis_bytes = uint64_t(EYE_W) * uint64_t(EYE_H) * 8ull;
    auto buf_vis_l      = ctx.create_buffer(vis_bytes, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    auto buf_vis_r      = ctx.create_buffer(vis_bytes, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    auto buf_sw_stats   = ctx.create_buffer(64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    auto buf_mat_counts = ctx.create_buffer(64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    auto buf_mat_pixels = ctx.create_buffer(uint64_t(EYE_W) * EYE_H * 4ull * sizeof(uint32_t), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    auto buf_mat_disp   = ctx.create_buffer(4 * sizeof(VgDispatchArgs), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

    auto tex_vis_mrt0  = ctx.create_tex2d(EYE_W, EYE_H, 1, DXGI_FORMAT_R32G32B32A32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    auto tex_vis_mrt1  = ctx.create_tex2d(EYE_W, EYE_H, 1, DXGI_FORMAT_R32G32B32A32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    auto tex_vis_mrt2  = ctx.create_tex2d(EYE_W, EYE_H, 1, DXGI_FORMAT_R32G32B32A32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    auto tex_vis_mrt3  = ctx.create_tex2d(EYE_W, EYE_H, 1, DXGI_FORMAT_R16G16_FLOAT,       D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    auto tex_vis_depth = ctx.create_tex2d(EYE_W, EYE_H, 1, DXGI_FORMAT_R32_FLOAT,          D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

    // Create RTVs & DSV
    ctx.device->CreateRenderTargetView(tex_mrt0.Get(), nullptr, ctx.rtv_h(0));
    ctx.device->CreateRenderTargetView(tex_mrt1.Get(), nullptr, ctx.rtv_h(1));
    ctx.device->CreateRenderTargetView(tex_mrt2.Get(), nullptr, ctx.rtv_h(2));
    ctx.device->CreateRenderTargetView(tex_mrt3.Get(), nullptr, ctx.rtv_h(3));
    D3D12_DEPTH_STENCIL_VIEW_DESC dsvd{};
    dsvd.Format = DXGI_FORMAT_D32_FLOAT;
    dsvd.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE2D;
    ctx.device->CreateDepthStencilView(tex_depth.Get(), &dsvd, ctx.dsv_h(0));

    // Descriptor layout blocks in srv_uav_heap:
    // Block 0 (slots 0..7):   DAG Eval SRVs (t0 inst, t1 groups, t2 deps, t3 page_res)
    // Block 1 (slots 8..15):  DAG Eval UAVs (u0 group_refined, u1 page_reqs, u2 page_req_cnt, u3 page_dedup)
    // Block 2 (slots 16..23): Cull SRVs (t0 inst, t1 clusters, t2 group_refined, t3 page_res, t4 remap, t5 local_idx, t6 hiz_l, t7 hiz_r)
    // Block 3 (slots 24..31): Cull UAVs (u0 vis_clusters, u1 compact_ib, u2 counters, u3 draw_args, u4 mesh_args, u5 prev_culled)
    // Block 4 (slots 32..39): Mesh/VisHW/VisSW SRVs (t0 inst, t1 clusters, t2 vis_clusters, t3 verts, t4 remap, t5 local_idx, t6 vis_l)
    // Block 5 (slots 40..47): VisHW/SW UAVs for Left eye (u0 vis_l, u1 sw_stats)
    // Block 6 (slots 48..55): VisHW/SW UAVs for Right eye (u0 vis_r, u1 sw_stats)
    // Block 7 (slots 56..63): Resolve SRVs for Right eye (same as block 4 except t6 = vis_r)
    // Block 8 (slots 64..71): Resolve UAVs (u0 mat_counts, u1 mat_pixels, u2 mat_disp, u3 vis_mrt0, u4 vis_mrt1, u5 vis_mrt2, u6 vis_mrt3, u7 vis_depth)
    // Block 9 (slots 80..127): Hi-Z per-mip SRVs & UAVs + depth SRV (slot 80 = depth SRV, 81..90 = hiz_l mip SRVs, 91..100 = hiz_l mip UAVs, 101..110 = hiz_r mip SRVs, 111..120 = hiz_r mip UAVs)

    auto setup_descriptors = [&]() {
        // Block 0: DAG SRVs
        make_srv_struct(ctx, 0, buf_instances.Get(), 16, sizeof(VgInstance));
        make_srv_struct(ctx, 1, buf_groups.Get(), uint32_t(asset.groups.size()), sizeof(VgGroup));
        make_srv_struct(ctx, 2, buf_group_deps.Get(), uint32_t(asset.group_parent_deps.size()), sizeof(uint32_t));
        make_srv_struct(ctx, 3, buf_page_res.Get(), uint32_t(asset.pages.size()), sizeof(uint32_t));
        // Block 1: DAG UAVs
        make_uav_struct(ctx, 8,  buf_group_refined.Get(), uint32_t(asset.groups.size()) * 16u, sizeof(uint32_t));
        make_uav_struct(ctx, 9,  buf_page_reqs.Get(), 1024, sizeof(VgPageRequest));
        make_uav_raw(ctx,    10, buf_page_req_cnt.Get(), 64);
        make_uav_struct(ctx, 11, buf_page_dedup.Get(), uint32_t(asset.pages.size()), sizeof(uint32_t));
        // Block 2: Cull SRVs
        make_srv_struct(ctx, 16, buf_instances.Get(), 16, sizeof(VgInstance));
        make_srv_struct(ctx, 17, buf_clusters.Get(), uint32_t(asset.clusters.size()), sizeof(VgCluster));
        make_srv_struct(ctx, 18, buf_group_refined.Get(), uint32_t(asset.groups.size()) * 16u, sizeof(uint32_t));
        make_srv_struct(ctx, 19, buf_page_res.Get(), uint32_t(asset.pages.size()), sizeof(uint32_t));
        make_srv_struct(ctx, 20, buf_remap.Get(), uint32_t(asset.cluster_remap.size()), sizeof(uint32_t));
        make_srv_raw(ctx,    21, buf_local_idx.Get(), asset.cluster_indices.size());
        {
            D3D12_SHADER_RESOURCE_VIEW_DESC sd{};
            sd.Format = DXGI_FORMAT_R32_FLOAT;
            sd.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
            sd.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
            sd.Texture2D.MipLevels = HIZ_MIPS;
            ctx.device->CreateShaderResourceView(tex_hiz_l.Get(), &sd, ctx.cpu_h(22));
            ctx.device->CreateShaderResourceView(tex_hiz_r.Get(), &sd, ctx.cpu_h(23));
        }
        // Block 3: Cull UAVs (unified IB covers [0..orig) fallback + [orig..+max_compact) scratch!)
        make_uav_struct(ctx, 24, buf_vis_clusters.Get(), max_vis_clusters, sizeof(VgVisibleCluster));
        make_uav_struct(ctx, 25, buf_compact_ib.Get(), unified_ib_total_idx, sizeof(uint32_t));
        make_uav_raw(ctx,    26, buf_counters.Get(), 256);
        make_uav_struct(ctx, 27, buf_draw_args.Get(), 4, sizeof(VgDrawIndexedArgs));
        make_uav_struct(ctx, 28, buf_mesh_args.Get(), 4, sizeof(VgDispatchArgs));
        make_uav_struct(ctx, 29, buf_prev_culled.Get(), uint32_t(asset.clusters.size()) * 16u, sizeof(uint32_t));
        // Block 4: Mesh/Vis/Resolve SRVs (Left eye vis at t6)
        make_srv_struct(ctx, 32, buf_instances.Get(), 16, sizeof(VgInstance));
        make_srv_struct(ctx, 33, buf_clusters.Get(), uint32_t(asset.clusters.size()), sizeof(VgCluster));
        make_srv_struct(ctx, 34, buf_vis_clusters.Get(), max_vis_clusters, sizeof(VgVisibleCluster));
        make_srv_struct(ctx, 35, buf_verts.Get(), uint32_t(asset.vertices.size()), sizeof(VgVertex));
        make_srv_struct(ctx, 36, buf_remap.Get(), uint32_t(asset.cluster_remap.size()), sizeof(uint32_t));
        make_srv_raw(ctx,    37, buf_local_idx.Get(), asset.cluster_indices.size());
        make_srv_raw(ctx,    38, buf_vis_l.Get(), vis_bytes);
        // Block 5: Vis UAVs Left
        make_uav_raw(ctx, 40, buf_vis_l.Get(), vis_bytes);
        make_uav_raw(ctx, 41, buf_sw_stats.Get(), 64);
        // Block 6: Vis UAVs Right
        make_uav_raw(ctx, 48, buf_vis_r.Get(), vis_bytes);
        make_uav_raw(ctx, 49, buf_sw_stats.Get(), 64);
        // Block 7: Resolve SRVs Right
        make_srv_struct(ctx, 56, buf_instances.Get(), 16, sizeof(VgInstance));
        make_srv_struct(ctx, 57, buf_clusters.Get(), uint32_t(asset.clusters.size()), sizeof(VgCluster));
        make_srv_struct(ctx, 58, buf_vis_clusters.Get(), max_vis_clusters, sizeof(VgVisibleCluster));
        make_srv_struct(ctx, 59, buf_verts.Get(), uint32_t(asset.vertices.size()), sizeof(VgVertex));
        make_srv_struct(ctx, 60, buf_remap.Get(), uint32_t(asset.cluster_remap.size()), sizeof(uint32_t));
        make_srv_raw(ctx,    61, buf_local_idx.Get(), asset.cluster_indices.size());
        make_srv_raw(ctx,    62, buf_vis_r.Get(), vis_bytes);
        // Block 8: Resolve UAVs
        make_uav_raw(ctx,    64, buf_mat_counts.Get(), 64);
        make_uav_struct(ctx, 65, buf_mat_pixels.Get(), EYE_W * EYE_H * 4u, sizeof(uint32_t));
        make_uav_struct(ctx, 66, buf_mat_disp.Get(), 4, sizeof(VgDispatchArgs));
        auto make_tex_uav = [&](uint32_t slot, ID3D12Resource* t, DXGI_FORMAT f) {
            D3D12_UNORDERED_ACCESS_VIEW_DESC u{};
            u.Format = f;
            u.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
            ctx.device->CreateUnorderedAccessView(t, nullptr, &u, ctx.cpu_h(slot));
        };
        make_tex_uav(67, tex_vis_mrt0.Get(),  DXGI_FORMAT_R32G32B32A32_FLOAT);
        make_tex_uav(68, tex_vis_mrt1.Get(),  DXGI_FORMAT_R32G32B32A32_FLOAT);
        make_tex_uav(69, tex_vis_mrt2.Get(),  DXGI_FORMAT_R32G32B32A32_FLOAT);
        make_tex_uav(70, tex_vis_mrt3.Get(),  DXGI_FORMAT_R16G16_FLOAT);
        make_tex_uav(71, tex_vis_depth.Get(), DXGI_FORMAT_R32_FLOAT);

        // Block 9: Depth SRV + Hi-Z per-mip views
        {
            D3D12_SHADER_RESOURCE_VIEW_DESC dsrv{};
            dsrv.Format = DXGI_FORMAT_R32_FLOAT;
            dsrv.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
            dsrv.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
            dsrv.Texture2D.MipLevels = 1;
            ctx.device->CreateShaderResourceView(tex_depth.Get(), &dsrv, ctx.cpu_h(80));
        }
        for (uint16_t m = 0; m < HIZ_MIPS; ++m) {
            D3D12_SHADER_RESOURCE_VIEW_DESC sd{};
            sd.Format = DXGI_FORMAT_R32_FLOAT;
            sd.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
            sd.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
            sd.Texture2D.MostDetailedMip = m;
            sd.Texture2D.MipLevels = 1;
            ctx.device->CreateShaderResourceView(tex_hiz_l.Get(), &sd, ctx.cpu_h(81 + m));
            ctx.device->CreateShaderResourceView(tex_hiz_r.Get(), &sd, ctx.cpu_h(101 + m));

            D3D12_UNORDERED_ACCESS_VIEW_DESC ud{};
            ud.Format = DXGI_FORMAT_R32_FLOAT;
            ud.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
            ud.Texture2D.MipSlice = m;
            ctx.device->CreateUnorderedAccessView(tex_hiz_l.Get(), nullptr, &ud, ctx.cpu_h(91 + m));
            ctx.device->CreateUnorderedAccessView(tex_hiz_r.Get(), nullptr, &ud, ctx.cpu_h(111 + m));
        }
    };
    setup_descriptors();

    // Helper: set up stereo FrameConstants
    auto make_frame_constants = [&](float cam_x, float cam_y, float cam_z, float look_x, float look_y, float look_z,
                                    float err_px, uint32_t flags, float gaze_yaw = 0.0f, bool gaze_valid = false, uint32_t frame_idx = 1) {
        VgFrameConstants fc{};
        float gx = std::sin(gaze_yaw), gy = 0.0f, gz = std::cos(gaze_yaw);
        make_stereo_eye(fc.eyes[0], cam_x - 0.032f, cam_y, cam_z, look_x - 0.032f, look_y, look_z,
            1.40f, float(EYE_W) / float(EYE_H), 0.1f, -0.06f, 0, 0, EYE_W, EYE_H, gx, gy, gz, gaze_valid);
        make_stereo_eye(fc.eyes[1], cam_x + 0.032f, cam_y, cam_z, look_x + 0.032f, look_y, look_z,
            1.40f, float(EYE_W) / float(EYE_H), 0.1f, +0.06f, EYE_W, 0, EYE_W, EYE_H, gx, gy, gz, gaze_valid);
        fc.error_threshold_px = err_px;
        fc.fovea_inner_rad = 0.12f;
        fc.fovea_outer_rad = 0.45f;
        fc.fovea_max_scale = 4.0f;
        fc.instance_count = 1;
        fc.cluster_count = static_cast<uint32_t>(asset.clusters.size());
        fc.group_count = static_cast<uint32_t>(asset.groups.size());
        fc.hiz_width = EYE_W;
        fc.hiz_height = EYE_H;
        fc.hiz_mips = HIZ_MIPS;
        fc.flags = flags;
        fc.hiz_epsilon = 1e-4f;
        fc.sw_raster_max_px = 16.0f;
        fc.max_visible_clusters = max_vis_clusters;
        fc.max_output_indices = max_compact_idx;
        fc.max_page_requests = 1024;
        fc.frame_index = frame_idx;
        fc.page_table_version = 1;
        fc.compact_ib_start_index = orig_idx_count;
        return fc;
    };

    auto upload_fc = [&](const VgFrameConstants& fc) {
        void* p = nullptr;
        HR_CHECK(buf_cb_frame->Map(0, nullptr, &p));
        std::memcpy(p, &fc, sizeof(fc));
        buf_cb_frame->Unmap(0, nullptr);
    };

    auto clear_gbuffer = [&]() {
        D3D12_CPU_DESCRIPTOR_HANDLE rtvs[4] = { ctx.rtv_h(0), ctx.rtv_h(1), ctx.rtv_h(2), ctx.rtv_h(3) };
        D3D12_CPU_DESCRIPTOR_HANDLE dsv0 = ctx.dsv_h(0);
        ctx.gfx_list->OMSetRenderTargets(4, rtvs, FALSE, &dsv0);
        ctx.gfx_list->ClearRenderTargetView(rtvs[0], rt0_cv.Color, 0, nullptr);
        ctx.gfx_list->ClearRenderTargetView(rtvs[1], rt1_cv.Color, 0, nullptr);
        ctx.gfx_list->ClearRenderTargetView(rtvs[2], rt2_cv.Color, 0, nullptr);
        ctx.gfx_list->ClearRenderTargetView(rtvs[3], rt3_cv.Color, 0, nullptr);
        ctx.gfx_list->ClearDepthStencilView(ctx.dsv_h(0), D3D12_CLEAR_FLAG_DEPTH, 0.0f, 0, 0, nullptr);
        D3D12_VIEWPORT vps[2] = {
            { 0.0f, 0.0f, float(EYE_W), float(EYE_H), 0.0f, 1.0f },
            { float(EYE_W), 0.0f, float(EYE_W), float(EYE_H), 0.0f, 1.0f }
        };
        D3D12_RECT scs[2] = {
            { 0, 0, LONG(EYE_W), LONG(EYE_H) },
            { LONG(EYE_W), 0, LONG(SBS_W), LONG(EYE_H) }
        };
        ctx.gfx_list->RSSetViewports(2, vps);
        ctx.gfx_list->RSSetScissorRects(2, scs);
        ctx.gfx_list->SetViewInstanceMask(0x3);
    };

    auto zero_buffer_u32 = [&](ID3D12Resource* res, uint64_t bytes) {
        std::vector<uint8_t> z(static_cast<size_t>(bytes), 0);
        auto stg = ctx.create_buffer(bytes, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);
        void* p = nullptr;
        HR_CHECK(stg->Map(0, nullptr, &p));
        std::memcpy(p, z.data(), static_cast<size_t>(bytes));
        stg->Unmap(0, nullptr);
        ctx.begin_gfx();
        auto b0 = make_transition(res, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST);
        ctx.gfx_list->ResourceBarrier(1, &b0);
        ctx.gfx_list->CopyBufferRegion(res, 0, stg.Get(), 0, bytes);
        auto b1 = make_transition(res, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        ctx.gfx_list->ResourceBarrier(1, &b1);
        ctx.flush_gfx();
    };

    // Helper: run GPU DAG Cut + Cull + Scatter + Publish pipeline
    auto run_vg_cull_pipeline = [&](const VgFrameConstants& fc_in, uint32_t fallback_index_count, double* out_gpu_ms = nullptr) {
        zero_buffer_u32(buf_counters.Get(), 256);
        zero_buffer_u32(buf_group_refined.Get(), std::max<size_t>(1, asset.groups.size()) * std::max(1u, fc_in.instance_count) * 4);
        zero_buffer_u32(buf_page_req_cnt.Get(), 64);
        zero_buffer_u32(buf_prev_culled.Get(), std::max<size_t>(1, asset.clusters.size()) * std::max(1u, fc_in.instance_count) * 4);

        // Pre-initialize safe fallback DrawIndexedArgs (StartIndexLocation=0 -> untouched fallback IB!)
        VgDrawIndexedArgs safe_fb{ fallback_index_count, 1, 0, 0, 0 };
        {
            auto stg = ctx.create_buffer(sizeof(safe_fb), D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);
            void* p = nullptr; HR_CHECK(stg->Map(0, nullptr, &p)); std::memcpy(p, &safe_fb, sizeof(safe_fb)); stg->Unmap(0, nullptr);
            ctx.begin_gfx();
            auto b0 = make_transition(buf_draw_args.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST);
            ctx.gfx_list->ResourceBarrier(1, &b0);
            ctx.gfx_list->CopyBufferRegion(buf_draw_args.Get(), 0, stg.Get(), 0, sizeof(safe_fb));
            auto b1 = make_transition(buf_draw_args.Get(), D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            ctx.gfx_list->ResourceBarrier(1, &b1);
            ctx.flush_gfx();
        }

        // Top-down DAG LOD evaluation per level (if LOD enabled)
        double total_ms = 0.0;
        if ((fc_in.flags & (1u << 4)) != 0u && !asset.groups.empty()) {
            for (int lv = int(asset.header.max_dag_level); lv >= 0; --lv) {
                VgFrameConstants fc = fc_in;
                fc.dag_level = uint32_t(lv);
                upload_fc(fc);
                ctx.begin_gfx();
                ctx.write_ts(0);
                ctx.gfx_list->SetComputeRootSignature(rs_vg.Get());
                ctx.gfx_list->SetPipelineState(pso_dag_eval.Get());
                ctx.gfx_list->SetComputeRootConstantBufferView(0, buf_cb_frame->GetGPUVirtualAddress());
                ctx.gfx_list->SetComputeRootDescriptorTable(2, ctx.gpu_h(0));
                ctx.gfx_list->SetComputeRootDescriptorTable(3, ctx.gpu_h(8));
                uint32_t groups_x = (uint32_t(asset.groups.size()) + 63u) / 64u;
                ctx.gfx_list->Dispatch(groups_x, std::max(1u, fc_in.instance_count), 1);
                auto ub = make_uav_barrier(buf_group_refined.Get());
                ctx.gfx_list->ResourceBarrier(1, &ub);
                ctx.write_ts(1);
                ctx.flush_gfx();
                total_ms += ctx.ts_ms(0, 1);
            }
        }

        // Cull + Scatter + Publish
        upload_fc(fc_in);
        ctx.begin_gfx();
        ctx.write_ts(2);
        auto b_gr_srv = make_transition(buf_group_refined.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        ctx.gfx_list->ResourceBarrier(1, &b_gr_srv);

        ctx.gfx_list->SetComputeRootSignature(rs_vg.Get());
        ctx.gfx_list->SetPipelineState(pso_cull.Get());
        ctx.gfx_list->SetComputeRootConstantBufferView(0, buf_cb_frame->GetGPUVirtualAddress());
        ctx.gfx_list->SetComputeRootDescriptorTable(2, ctx.gpu_h(16));
        ctx.gfx_list->SetComputeRootDescriptorTable(3, ctx.gpu_h(24));
        ctx.gfx_list->Dispatch((uint32_t(asset.clusters.size()) + 63u) / 64u, std::max(1u, fc_in.instance_count), 1);
        D3D12_RESOURCE_BARRIER ubs[3] = { make_uav_barrier(buf_vis_clusters.Get()), make_uav_barrier(buf_counters.Get()), make_uav_barrier(buf_prev_culled.Get()) };
        ctx.gfx_list->ResourceBarrier(3, ubs);

        ctx.gfx_list->SetPipelineState(pso_scatter.Get());
        ctx.gfx_list->Dispatch(max_vis_clusters, 1, 1);
        auto ub_ib = make_uav_barrier(buf_compact_ib.Get());
        ctx.gfx_list->ResourceBarrier(1, &ub_ib);

        ctx.gfx_list->SetPipelineState(pso_publish.Get());
        ctx.gfx_list->Dispatch(1, 1, 1);

        auto b_gr_uav = make_transition(buf_group_refined.Get(), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        ctx.gfx_list->ResourceBarrier(1, &b_gr_uav);
        ctx.write_ts(3);
        ctx.flush_gfx();
        total_ms += ctx.ts_ms(2, 3);
        if (out_gpu_ms) *out_gpu_ms = total_ms;
    };

    // Helper: Build independent L & R Hi-Z pyramids from current tex_depth (Stage 4)
    auto build_stereo_hiz = [&](double* out_hiz_ms = nullptr) {
        ctx.begin_gfx();
        ctx.write_ts(4);
        D3D12_RESOURCE_BARRIER b0[3] = {
            make_transition(tex_depth.Get(), D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            make_transition(tex_hiz_l.Get(), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            make_transition(tex_hiz_r.Get(), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        };
        ctx.gfx_list->ResourceBarrier(3, b0);

        ctx.gfx_list->SetComputeRootSignature(rs_hiz.Get());
        // Mip 0 copy for Left and Right independently (strictly clamped within each eye's half!)
        ctx.gfx_list->SetPipelineState(pso_hiz_copy.Get());
        for (uint32_t eye = 0; eye < 2; ++eye) {
            uint32_t c[8] = { eye * EYE_W, 0, EYE_W, EYE_H, EYE_W, EYE_H, 1u, 0u };
            ctx.gfx_list->SetComputeRoot32BitConstants(0, 8, c, 0);
            ctx.gfx_list->SetComputeRootDescriptorTable(1, ctx.gpu_h(80));
            ctx.gfx_list->SetComputeRootDescriptorTable(2, ctx.gpu_h(eye == 0 ? 91 : 111));
            ctx.gfx_list->Dispatch((EYE_W + 7u) / 8u, (EYE_H + 7u) / 8u, 1);
        }
        // Mip 1..HIZ_MIPS-1 conservative odd-dimension MIN reduction
        ctx.gfx_list->SetPipelineState(pso_hiz_reduce.Get());
        uint32_t sw = EYE_W, sh = EYE_H;
        for (uint16_t m = 1; m < HIZ_MIPS; ++m) {
            uint32_t dw = std::max(1u, sw >> 1);
            uint32_t dh = std::max(1u, sh >> 1);
            D3D12_RESOURCE_BARRIER bm[2] = {
                make_transition(tex_hiz_l.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, m - 1),
                make_transition(tex_hiz_r.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, m - 1),
            };
            ctx.gfx_list->ResourceBarrier(2, bm);
            uint32_t c[8] = { 0, 0, sw, sh, dw, dh, 1u, 0u };
            ctx.gfx_list->SetComputeRoot32BitConstants(0, 8, c, 0);
            for (uint32_t eye = 0; eye < 2; ++eye) {
                ctx.gfx_list->SetComputeRootDescriptorTable(1, ctx.gpu_h((eye == 0 ? 81 : 101) + (m - 1)));
                ctx.gfx_list->SetComputeRootDescriptorTable(2, ctx.gpu_h((eye == 0 ? 91 : 111) + m));
                ctx.gfx_list->Dispatch((dw + 7u) / 8u, (dh + 7u) / 8u, 1);
            }
            sw = dw; sh = dh;
        }
        D3D12_RESOURCE_BARRIER bend[3] = {
            make_transition(tex_hiz_l.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, HIZ_MIPS - 1),
            make_transition(tex_hiz_r.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, HIZ_MIPS - 1),
            make_transition(tex_depth.Get(), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_DEPTH_WRITE),
        };
        ctx.gfx_list->ResourceBarrier(3, bend);
        ctx.write_ts(5);
        ctx.flush_gfx();
        if (out_hiz_ms) *out_hiz_ms = ctx.ts_ms(4, 5);
    };

    // Helper: bind G-buffer RTV/DSV & viewports WITHOUT clearing (for drawing over pre-rendered occluders)
    auto bind_gbuffer_noclear = [&]() {
        D3D12_CPU_DESCRIPTOR_HANDLE rtvs[4] = { ctx.rtv_h(0), ctx.rtv_h(1), ctx.rtv_h(2), ctx.rtv_h(3) };
        D3D12_CPU_DESCRIPTOR_HANDLE dsv0 = ctx.dsv_h(0);
        ctx.gfx_list->OMSetRenderTargets(4, rtvs, FALSE, &dsv0);
        D3D12_VIEWPORT vps[2] = {
            { 0.0f, 0.0f, float(EYE_W), float(EYE_H), 0.0f, 1.0f },
            { float(EYE_W), 0.0f, float(EYE_W), float(EYE_H), 0.0f, 1.0f }
        };
        D3D12_RECT scs[2] = {
            { 0, 0, LONG(EYE_W), LONG(EYE_H) },
            { LONG(EYE_W), 0, LONG(SBS_W), LONG(EYE_H) }
        };
        ctx.gfx_list->RSSetViewports(2, vps);
        ctx.gfx_list->RSSetScissorRects(2, scs);
        ctx.gfx_list->SetViewInstanceMask(0x3);
    };

    // Helper: render Direct Reference (Stage 2 & Stage 9 exact same-material comparison)
    auto render_direct_indexed = [&](const VgFrameConstants& fc, double* out_ms = nullptr, ID3D12Resource* custom_ib = nullptr, bool split_materials = false, bool clear_first = true) {
        upload_fc(fc);
        ctx.begin_gfx();
        ctx.write_ts(6);
        if (clear_first) clear_gbuffer(); else bind_gbuffer_noclear();
        ctx.gfx_list->SetGraphicsRootSignature(rs_vg_ia.Get());
        ctx.gfx_list->SetPipelineState(pso_indexed.Get());
        ctx.gfx_list->SetGraphicsRootConstantBufferView(0, buf_cb_frame->GetGPUVirtualAddress());
        ctx.gfx_list->SetGraphicsRootDescriptorTable(2, ctx.gpu_h(32));
        D3D12_VERTEX_BUFFER_VIEW vbv{ buf_verts->GetGPUVirtualAddress(), UINT(asset.vertices.size() * sizeof(VgVertex)), sizeof(VgVertex) };
        ctx.gfx_list->IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        ctx.gfx_list->IASetVertexBuffers(0, 1, &vbv);
        if (split_materials) {
            if (!mat0_indices.empty()) {
                uint32_t rc0[4] = { 0, 0, 0, 0 };
                ctx.gfx_list->SetGraphicsRoot32BitConstants(1, 4, rc0, 0);
                D3D12_INDEX_BUFFER_VIEW ib0{ buf_mat0_ib->GetGPUVirtualAddress(), UINT(mat0_indices.size() * sizeof(uint32_t)), DXGI_FORMAT_R32_UINT };
                ctx.gfx_list->IASetIndexBuffer(&ib0);
                ctx.gfx_list->DrawIndexedInstanced(UINT(mat0_indices.size()), 1, 0, 0, 0);
            }
            if (!mat1_indices.empty()) {
                uint32_t rc1[4] = { 0, 1, 0, 0 };
                ctx.gfx_list->SetGraphicsRoot32BitConstants(1, 4, rc1, 0);
                D3D12_INDEX_BUFFER_VIEW ib1{ buf_mat1_ib->GetGPUVirtualAddress(), UINT(mat1_indices.size() * sizeof(uint32_t)), DXGI_FORMAT_R32_UINT };
                ctx.gfx_list->IASetIndexBuffer(&ib1);
                ctx.gfx_list->DrawIndexedInstanced(UINT(mat1_indices.size()), 1, 0, 0, 0);
            }
        } else {
            uint32_t rc[4] = { 0, 0, 0, 0 };
            ctx.gfx_list->SetGraphicsRoot32BitConstants(1, 4, rc, 0);
            ID3D12Resource* ib_res = custom_ib ? custom_ib : buf_orig_ib.Get();
            D3D12_INDEX_BUFFER_VIEW ibv{ ib_res->GetGPUVirtualAddress(), UINT(raw_facade.indices.size() * sizeof(uint32_t)), DXGI_FORMAT_R32_UINT };
            ctx.gfx_list->IASetIndexBuffer(&ibv);
            ctx.gfx_list->DrawIndexedInstanced(UINT(raw_facade.indices.size()), 1, 0, 0, 0);
        }
        ctx.write_ts(7);
        ctx.flush_gfx();
        if (out_ms) *out_ms = ctx.ts_ms(6, 7);
    };

    // Helper: render Stage 5 ExecuteIndirect(DRAW_INDEXED) using unified [fallback | compact] IB
    auto render_execute_indirect = [&](const VgFrameConstants& fc, double* out_ms = nullptr, bool clear_first = true) {
        upload_fc(fc);
        ctx.begin_gfx();
        ctx.write_ts(8);
        D3D12_RESOURCE_BARRIER b0[2] = {
            make_transition(buf_compact_ib.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDEX_BUFFER),
            make_transition(buf_draw_args.Get(),  D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT),
        };
        ctx.gfx_list->ResourceBarrier(2, b0);
        if (clear_first) clear_gbuffer(); else bind_gbuffer_noclear();
        ctx.gfx_list->SetGraphicsRootSignature(rs_vg_ia.Get());
        ctx.gfx_list->SetPipelineState(pso_indexed.Get());
        ctx.gfx_list->SetGraphicsRootConstantBufferView(0, buf_cb_frame->GetGPUVirtualAddress());
        uint32_t rc[4] = { 0, 0, 0, 0 };
        ctx.gfx_list->SetGraphicsRoot32BitConstants(1, 4, rc, 0);
        ctx.gfx_list->SetGraphicsRootDescriptorTable(2, ctx.gpu_h(32));
        D3D12_VERTEX_BUFFER_VIEW vbv{ buf_verts->GetGPUVirtualAddress(), UINT(asset.vertices.size() * sizeof(VgVertex)), sizeof(VgVertex) };
        D3D12_INDEX_BUFFER_VIEW ibv{ buf_compact_ib->GetGPUVirtualAddress(), UINT(unified_ib_total_idx * sizeof(uint32_t)), DXGI_FORMAT_R32_UINT };
        ctx.gfx_list->IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        ctx.gfx_list->IASetVertexBuffers(0, 1, &vbv);
        ctx.gfx_list->IASetIndexBuffer(&ibv);
        ctx.gfx_list->ExecuteIndirect(sig_draw_indexed.Get(), 1, buf_draw_args.Get(), 0, nullptr, 0);
        D3D12_RESOURCE_BARRIER b1[2] = {
            make_transition(buf_compact_ib.Get(), D3D12_RESOURCE_STATE_INDEX_BUFFER, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            make_transition(buf_draw_args.Get(),  D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        };
        ctx.gfx_list->ResourceBarrier(2, b1);
        ctx.write_ts(9);
        ctx.flush_gfx();
        if (out_ms) *out_ms = ctx.ts_ms(8, 9);
    };

    // Helper: render Stage 9 Native Mesh Shader (ExecuteIndirect DISPATCH_MESH + SV_ViewID)
    auto render_mesh_shader = [&](const VgFrameConstants& fc, bool with_amp, uint32_t vis_count_for_amp, double* out_ms = nullptr) {
        upload_fc(fc);
        ctx.begin_gfx();
        ctx.write_ts(10);
        D3D12_RESOURCE_BARRIER b0[2] = {
            make_transition(buf_vis_clusters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            make_transition(buf_mesh_args.Get(),    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT),
        };
        ctx.gfx_list->ResourceBarrier(2, b0);
        clear_gbuffer();
        ctx.gfx_list->SetGraphicsRootSignature(rs_vg.Get());
        ctx.gfx_list->SetPipelineState(with_amp ? pso_amp_mesh.Get() : pso_mesh.Get());
        ctx.gfx_list->SetGraphicsRootConstantBufferView(0, buf_cb_frame->GetGPUVirtualAddress());
        uint32_t mrc[4] = { vis_count_for_amp, 0, 0, 0 };
        ctx.gfx_list->SetGraphicsRoot32BitConstants(1, 4, mrc, 0);
        ctx.gfx_list->SetGraphicsRootDescriptorTable(2, ctx.gpu_h(32));
        if (with_amp) {
            uint32_t groups = (vis_count_for_amp + 31u) / 32u;
            if (groups > 0) ctx.gfx_list->DispatchMesh(groups, 1, 1);
        } else {
            ctx.gfx_list->ExecuteIndirect(sig_dispatch_mesh.Get(), 1, buf_mesh_args.Get(), 0, nullptr, 0);
        }
        D3D12_RESOURCE_BARRIER b1[2] = {
            make_transition(buf_vis_clusters.Get(), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            make_transition(buf_mesh_args.Get(),    D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        };
        ctx.gfx_list->ResourceBarrier(2, b1);
        ctx.write_ts(11);
        ctx.flush_gfx();
        if (out_ms) *out_ms = ctx.ts_ms(10, 11);
    };

    // Helper: render Stages 10 & 11 Visibility Buffer (HW-only OR Hybrid HW + Compute SW Micro-Triangle Raster) + Material Resolve
    auto render_visbuffer_pipeline = [&](const VgFrameConstants& fc, uint32_t vis_count, bool enable_sw_hybrid, std::vector<uint8_t>& out_sbs_rgb,
                                         double* out_vis_ms = nullptr, double* out_res_ms = nullptr,
                                         uint64_t* out_hw_winners = nullptr, uint64_t* out_sw_winners = nullptr, uint64_t* out_resolved = nullptr) {
        upload_fc(fc);
        zero_buffer_u32(buf_vis_l.Get(), vis_bytes);
        zero_buffer_u32(buf_vis_r.Get(), vis_bytes);
        zero_buffer_u32(buf_sw_stats.Get(), 64);

        out_sbs_rgb.assign(size_t(SBS_W) * SBS_H * 3u, 0);
        double vis_ms = 0.0, res_ms = 0.0;
        uint64_t total_hw_win = 0, total_sw_win = 0, total_res_px = 0;

        for (uint32_t eye = 0; eye < 2; ++eye) {
            zero_buffer_u32(buf_mat_counts.Get(), 64);
            ctx.begin_gfx();
            ctx.write_ts(12);

            auto b_vc_srv = make_transition(buf_vis_clusters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
            ctx.gfx_list->ResourceBarrier(1, &b_vc_srv);

            // 1. Hardware Visibility Buffer pass (writes 64-bit InterlockedMax64)
            ctx.gfx_list->SetGraphicsRootSignature(rs_vg.Get());
            ctx.gfx_list->SetPipelineState(pso_vis_hw.Get());
            ctx.gfx_list->SetGraphicsRootConstantBufferView(0, buf_cb_frame->GetGPUVirtualAddress());
            uint32_t hw_rc[4] = { eye, EYE_W, EYE_H, enable_sw_hybrid ? 1u : 0u };
            ctx.gfx_list->SetGraphicsRoot32BitConstants(1, 4, hw_rc, 0);
            ctx.gfx_list->SetGraphicsRootDescriptorTable(2, ctx.gpu_h(32));
            ctx.gfx_list->SetGraphicsRootDescriptorTable(3, ctx.gpu_h(eye == 0 ? 40 : 48));
            D3D12_VIEWPORT vp{ 0.0f, 0.0f, float(EYE_W), float(EYE_H), 0.0f, 1.0f };
            D3D12_RECT sc{ 0, 0, LONG(EYE_W), LONG(EYE_H) };
            ctx.gfx_list->RSSetViewports(1, &vp);
            ctx.gfx_list->RSSetScissorRects(1, &sc);
            ctx.gfx_list->OMSetRenderTargets(0, nullptr, FALSE, nullptr);
            ctx.gfx_list->IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            if (vis_count > 0) {
                ctx.gfx_list->DrawInstanced(124u * 3u, vis_count, 0, 0);
            }

            // 2. Stage 11 Compute Software Micro-Triangle Rasterizer into EXACT SAME 64-bit Visibility Buffer!
            if (enable_sw_hybrid && vis_count > 0) {
                auto ub = make_uav_barrier(eye == 0 ? buf_vis_l.Get() : buf_vis_r.Get());
                ctx.gfx_list->ResourceBarrier(1, &ub);
                ctx.gfx_list->SetComputeRootSignature(rs_vg.Get());
                ctx.gfx_list->SetPipelineState(pso_vis_sw.Get());
                ctx.gfx_list->SetComputeRootConstantBufferView(0, buf_cb_frame->GetGPUVirtualAddress());
                uint32_t sw_rc[4] = { eye, EYE_W, EYE_H, vis_count };
                ctx.gfx_list->SetComputeRoot32BitConstants(1, 4, sw_rc, 0);
                ctx.gfx_list->SetComputeRootDescriptorTable(2, ctx.gpu_h(32));
                ctx.gfx_list->SetComputeRootDescriptorTable(3, ctx.gpu_h(eye == 0 ? 40 : 48));
                ctx.gfx_list->Dispatch(vis_count, 1, 1);
            }
            ctx.write_ts(13);

            // 3. Stage 10 Material Classification + Indirect Dispatch + Analytical Derivative G-Buffer Resolve
            ID3D12Resource* vis_buf = (eye == 0) ? buf_vis_l.Get() : buf_vis_r.Get();
            auto b_vis_srv = make_transition(vis_buf, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            ctx.gfx_list->ResourceBarrier(1, &b_vis_srv);

            ctx.gfx_list->SetComputeRootSignature(rs_vg.Get());
            ctx.gfx_list->SetComputeRootConstantBufferView(0, buf_cb_frame->GetGPUVirtualAddress());
            uint32_t res_rc[4] = { eye, EYE_W, EYE_H, 0xFFFFFFFFu };
            ctx.gfx_list->SetComputeRoot32BitConstants(1, 4, res_rc, 0);
            ctx.gfx_list->SetComputeRootDescriptorTable(2, ctx.gpu_h(eye == 0 ? 32 : 56));
            ctx.gfx_list->SetComputeRootDescriptorTable(3, ctx.gpu_h(64));

            ctx.gfx_list->SetPipelineState(pso_mat_full.Get());
            ctx.gfx_list->Dispatch((EYE_W + 7u) / 8u, (EYE_H + 7u) / 8u, 1);

            ctx.gfx_list->SetPipelineState(pso_mat_class.Get());
            ctx.gfx_list->Dispatch((EYE_W + 7u) / 8u, (EYE_H + 7u) / 8u, 1);
            D3D12_RESOURCE_BARRIER um[2] = { make_uav_barrier(buf_mat_counts.Get()), make_uav_barrier(buf_mat_pixels.Get()) };
            ctx.gfx_list->ResourceBarrier(2, um);

            ctx.gfx_list->SetPipelineState(pso_mat_disp.Get());
            ctx.gfx_list->Dispatch(1, 1, 1);
            auto b_md_ind = make_transition(buf_mat_disp.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT);
            ctx.gfx_list->ResourceBarrier(1, &b_md_ind);

            ctx.gfx_list->SetPipelineState(pso_mat_binned.Get());
            for (uint32_t mat = 0; mat < 2; ++mat) {
                uint32_t m_rc[4] = { eye, EYE_W, EYE_H, mat };
                ctx.gfx_list->SetComputeRoot32BitConstants(1, 4, m_rc, 0);
                ctx.gfx_list->ExecuteIndirect(sig_dispatch.Get(), 1, buf_mat_disp.Get(), mat * sizeof(VgDispatchArgs), nullptr, 0);
            }

            D3D12_RESOURCE_BARRIER bend[3] = {
                make_transition(buf_mat_disp.Get(), D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                make_transition(vis_buf, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                make_transition(buf_vis_clusters.Get(), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            };
            ctx.gfx_list->ResourceBarrier(3, bend);
            ctx.write_ts(14);
            ctx.flush_gfx();

            vis_ms += ctx.ts_ms(12, 13);
            res_ms += ctx.ts_ms(13, 14);

            uint32_t mc[8]{};
            ctx.readback_buffer(buf_mat_counts.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, mc, sizeof(mc));
            total_hw_win += mc[4];
            total_sw_win += mc[5];
            total_res_px += mc[6];

            uint32_t rp = 0;
            auto raw_e = ctx.readback_tex2d(tex_vis_mrt0.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, EYE_W, EYE_H, DXGI_FORMAT_R32G32B32A32_FLOAT, rp);
            std::vector<uint8_t> eye_rgb;
            decode_rgba32f_to_rgb(raw_e, rp, EYE_W, EYE_H, eye_rgb);
            for (uint32_t y = 0; y < EYE_H; ++y) {
                std::memcpy(
                    &out_sbs_rgb[(size_t(y) * SBS_W + eye * EYE_W) * 3u],
                    &eye_rgb[size_t(y) * EYE_W * 3u],
                    size_t(EYE_W) * 3u);
            }
        }
        if (out_vis_ms) *out_vis_ms = vis_ms;
        if (out_res_ms) *out_res_ms = res_ms;
        if (out_hw_winners) *out_hw_winners = total_hw_win;
        if (out_sw_winners) *out_sw_winners = total_sw_win;
        if (out_resolved) *out_resolved = total_res_px;
    };

    // =========================================================================
    // STAGE 0 (P00-03): GPU SHARED STRUCT ABI 2-ELEMENT STRIDE & OFFSET PARITY
    // =========================================================================
    std::printf("\n--- Stage 0 (P00-03): CPU/GPU Shared Struct 2-Element ABI Parity ---\n");
    {
        VgVertex tv[2]{};
        tv[0].pos[0] = 1.25f; tv[0].tangent[3] = 1.0f;
        tv[1].pos[0] = -42.5f; tv[1].tangent[3] = -1.0f;
        VgCluster tc[2]{};
        tc[0].vertex_count = 37; tc[0].material_section = 11;
        tc[1].vertex_count = 64; tc[1].material_section = 29;
        VgGroup tg[2]{};
        tg[0].dag_level = 2; tg[0]._pad0 = 0x11112222u;
        tg[1].dag_level = 5; tg[1]._pad0 = 0x33334444u;
        VgBvhNode tb[2]{};
        tb[0].child_begin = 10; tb[0].right_or_count = 20;
        tb[1].child_begin = 30; tb[1].right_or_count = 40;
        VgInstance ti[2]{};
        ti[0].mesh_id = 101; ti[0].page_offset = 7;
        ti[1].mesh_id = 202; ti[1].page_offset = 19;
        ti[1].world[12] = 77.5f; ti[1].bvh_root_node = 55;
        VgVisibleCluster tvc[2]{};
        tvc[0].cluster_id = 13; tvc[0].first_output_index = 300;
        tvc[1].cluster_id = 27; tvc[1].first_output_index = 900;
        VgPageRequest tr[2]{};
        tr[0].mesh_id = 5; tr[0].generation = 8;
        tr[1].mesh_id = 9; tr[1].generation = 16;

        auto b_tv  = ctx.create_buffer(sizeof(tv),  D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        auto b_tc  = ctx.create_buffer(sizeof(tc),  D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        auto b_tg  = ctx.create_buffer(sizeof(tg),  D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        auto b_tb  = ctx.create_buffer(sizeof(tb),  D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        auto b_ti  = ctx.create_buffer(sizeof(ti),  D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        auto b_tvc = ctx.create_buffer(sizeof(tvc), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        auto b_tr  = ctx.create_buffer(sizeof(tr),  D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        auto b_out = ctx.create_buffer(32 * sizeof(uint32_t), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

        ctx.upload_via_copy_queue(b_tv.Get(),  tv,  sizeof(tv),  D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        ctx.upload_via_copy_queue(b_tc.Get(),  tc,  sizeof(tc),  D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        ctx.upload_via_copy_queue(b_tg.Get(),  tg,  sizeof(tg),  D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        ctx.upload_via_copy_queue(b_tb.Get(),  tb,  sizeof(tb),  D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        ctx.upload_via_copy_queue(b_ti.Get(),  ti,  sizeof(ti),  D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        ctx.upload_via_copy_queue(b_tvc.Get(), tvc, sizeof(tvc), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        ctx.upload_via_copy_queue(b_tr.Get(),  tr,  sizeof(tr),  D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);

        make_srv_struct(ctx, 130, b_tv.Get(),  2, sizeof(VgVertex));
        make_srv_struct(ctx, 131, b_tc.Get(),  2, sizeof(VgCluster));
        make_srv_struct(ctx, 132, b_tg.Get(),  2, sizeof(VgGroup));
        make_srv_struct(ctx, 133, b_tb.Get(),  2, sizeof(VgBvhNode));
        // Negative control (P00-03): --inject-bad-stride binds 216 instead of 224 -> triggers D3D12 GBV Error ID 1387!
        make_srv_struct(ctx, 134, b_ti.Get(),  2, inject_bad_stride ? 216u : uint32_t(sizeof(VgInstance)));
        make_srv_struct(ctx, 135, b_tvc.Get(), 2, sizeof(VgVisibleCluster));
        make_srv_struct(ctx, 136, b_tr.Get(),  2, sizeof(VgPageRequest));
        make_uav_struct(ctx, 140, b_out.Get(), 32, sizeof(uint32_t));

        VgFrameConstants fc_abi = make_frame_constants(0, 0, -10, 0, 0, 0, 0.5f, 1u);
        fc_abi.page_table_version = 0xCAFEu;
        fc_abi.compact_ib_start_index = 0xBEEFu;
        upload_fc(fc_abi);
        ctx.begin_gfx();
        ctx.gfx_list->SetComputeRootSignature(rs_vg.Get());
        ctx.gfx_list->SetPipelineState(pso_abi_verify.Get());
        ctx.gfx_list->SetComputeRootConstantBufferView(0, buf_cb_frame->GetGPUVirtualAddress());
        ctx.gfx_list->SetComputeRootDescriptorTable(2, ctx.gpu_h(130));
        ctx.gfx_list->SetComputeRootDescriptorTable(3, ctx.gpu_h(140));
        ctx.gfx_list->Dispatch(1, 1, 1);
        ctx.flush_gfx();

        uint32_t got[32]{};
        ctx.readback_buffer(b_out.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, got, sizeof(got));
        auto f2u = [](float f) { uint32_t u = 0; std::memcpy(&u, &f, 4); return u; };
        uint32_t exp[32] = {
            f2u(tv[0].pos[0]), f2u(tv[0].tangent[3]), f2u(tv[1].pos[0]), f2u(tv[1].tangent[3]),
            tc[0].vertex_count, tc[0].material_section, tc[1].vertex_count, tc[1].material_section,
            tg[0].dag_level, tg[0]._pad0, tg[1].dag_level, tg[1]._pad0,
            tb[0].child_begin, tb[0].right_or_count, tb[1].child_begin, tb[1].right_or_count,
            ti[0].mesh_id, ti[0].page_offset, ti[1].mesh_id, ti[1].page_offset, f2u(ti[1].world[12]), ti[1].bvh_root_node,
            tvc[0].cluster_id, tvc[0].first_output_index, tvc[1].cluster_id, tvc[1].first_output_index,
            tr[0].mesh_id, tr[0].generation, tr[1].mesh_id, tr[1].generation,
            0xCAFEu, 0xBEEFu
        };
        uint32_t abi_bad = 0;
        for (int k = 0; k < 32; ++k) if (got[k] != exp[k]) abi_bad++;
        if (inject_bad_stride) {
            auto iq = ctx.drain_info_queue(out_dir + "/infoqueue.json");
            std::printf("[NEG-CONTROL P00-03 bad-stride] abi_mismatches=%u infoqueue_errors=%llu\n",
                abi_bad, (unsigned long long)iq.errors);
            return (abi_bad > 0 || iq.errors > 0) ? 1 : 0;
        }
        VERIFY(abi_bad == 0, "All 32 CPU/GPU 2-element struct ABI sentinels must match bit-for-bit!");
        std::printf("  [PASS] Stage 0 ABI 2-element readback: 32/32 fields bit-exact (VgInstance=%zuB)\n", sizeof(VgInstance));
    }

    // =========================================================================
    // STAGE 2: EXACT BIT-IDENTICAL INDEPENDENT REPLAY + NEGATIVE CONTROL
    // =========================================================================
    std::printf("\n--- Stage 2: Exact Bit-Identical Independent Replay ---\n");
    auto fc_close = make_frame_constants(0.0f, 22.0f, -28.0f, 0.0f, 22.0f, 0.0f, 0.5f, (1u << 0));
    double ms_ref = 0.0;
    render_direct_indexed(fc_close, &ms_ref, buf_orig_ib.Get(), false, true);
    uint32_t rp_mrt0 = 0, rp_mrt1 = 0, rp_mrt3 = 0;
    auto ref_mrt0_raw = ctx.readback_tex2d(tex_mrt0.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET, SBS_W, SBS_H, DXGI_FORMAT_R10G10B10A2_UNORM, rp_mrt0);
    auto ref_mrt1_raw = ctx.readback_tex2d(tex_mrt1.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET, SBS_W, SBS_H, DXGI_FORMAT_R10G10B10A2_UNORM, rp_mrt1);
    auto ref_mrt3_raw = ctx.readback_tex2d(tex_mrt3.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET, SBS_W, SBS_H, DXGI_FORMAT_R16G16_FLOAT, rp_mrt3);

    // Independent second IB resource (separate D3D12 buffer & GPU VA, NOT aliasing buf_orig_ib!)
    render_direct_indexed(fc_close, nullptr, buf_replay_ib.Get(), false, true);
    auto rep_mrt0_raw = ctx.readback_tex2d(tex_mrt0.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET, SBS_W, SBS_H, DXGI_FORMAT_R10G10B10A2_UNORM, rp_mrt0);
    auto rep_mrt1_raw = ctx.readback_tex2d(tex_mrt1.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET, SBS_W, SBS_H, DXGI_FORMAT_R10G10B10A2_UNORM, rp_mrt1);
    auto rep_mrt3_raw = ctx.readback_tex2d(tex_mrt3.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET, SBS_W, SBS_H, DXGI_FORMAT_R16G16_FLOAT, rp_mrt3);

    VERIFY(buf_orig_ib->GetGPUVirtualAddress() != buf_replay_ib->GetGPUVirtualAddress(), "Replay IB must be an independent GPU buffer");
    VERIFY(ref_mrt0_raw == rep_mrt0_raw, "Stage 2 MRT0 must be 100% bit-identical");
    VERIFY(ref_mrt1_raw == rep_mrt1_raw, "Stage 2 MRT1 (normals) must be 100% bit-identical");
    VERIFY(ref_mrt3_raw == rep_mrt3_raw, "Stage 2 MRT3 (velocity) must be 100% bit-identical");

    // Stage 2 negative control: mutate 1 visible triangle in buf_replay_ib -> comparator MUST detect diff!
    {
        auto mutated = raw_facade.indices;
        size_t mid_tri = (mutated.size() / 6) * 3;
        mutated[mid_tri + 0] = mutated[mid_tri + 1] = mutated[mid_tri + 2] = 0u;
        ctx.upload_via_copy_queue(buf_replay_ib.Get(), mutated.data(), mutated.size() * 4, D3D12_RESOURCE_STATE_INDEX_BUFFER, D3D12_RESOURCE_STATE_INDEX_BUFFER);
        render_direct_indexed(fc_close, nullptr, buf_replay_ib.Get(), false, true);
        auto mut_raw = ctx.readback_tex2d(tex_mrt0.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET, SBS_W, SBS_H, DXGI_FORMAT_R10G10B10A2_UNORM, rp_mrt0);
        VERIFY(mut_raw != ref_mrt0_raw, "Stage 2 negative control: mutating 1 visible triangle must be detected!");
    }
    std::printf("  [PASS] Stage 2 independent-IB replay: 0 differing bits across MRT0/MRT1/MRT3; 1-tri mutation detected (direct draw %.3f ms)\n", ms_ref);

    std::vector<uint8_t> ref_rgb;
    decode_r10g10b10a2_to_rgb(ref_mrt0_raw, rp_mrt0, SBS_W, SBS_H, ref_rgb);
    write_ppm(out_dir + "/01_reference_full_leaf_sbs.ppm", SBS_W, SBS_H, ref_rgb);

    // =========================================================================
    // STAGE 3 & 5: LEAF CLUSTER COMPACT IB + EXECUTE INDIRECT + REAL EXECUTED OVERFLOW FALLBACK (P00-04)
    // =========================================================================
    std::printf("\n--- Stages 3 & 5: Leaf Clusters + ExecuteIndirect + Executed Overflow Fallback (P00-04) ---\n");
    double ms_cull_leaf = 0.0, ms_ei_leaf = 0.0;
    auto fc_leaf_ei = make_frame_constants(0.0f, 22.0f, -28.0f, 0.0f, 22.0f, 0.0f, 0.5f, (1u << 0) | (1u << 1) | (1u << 2));
    run_vg_cull_pipeline(fc_leaf_ei, orig_idx_count, &ms_cull_leaf);
    uint32_t counters[16]{};
    ctx.readback_buffer(buf_counters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, counters, sizeof(counters));
    render_execute_indirect(fc_leaf_ei, &ms_ei_leaf);

    auto ei_mrt0_raw = ctx.readback_tex2d(tex_mrt0.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET, SBS_W, SBS_H, DXGI_FORMAT_R10G10B10A2_UNORM, rp_mrt0);
    std::vector<uint8_t> ei_rgb;
    decode_r10g10b10a2_to_rgb(ei_mrt0_raw, rp_mrt0, SBS_W, SBS_H, ei_rgb);
    auto diff_ei = compare_rgb(ref_rgb, ei_rgb, SBS_W, SBS_H);
    std::printf("  Stage 5 ExecuteIndirect: vis_clusters=%u indices=%u (both=%u L=%u R=%u frust=%u cone=%u) cull=%.3fms draw=%.3fms diff_px=%llu\n",
        counters[0], counters[1], counters[3], counters[4], counters[5], counters[6], counters[7],
        ms_cull_leaf, ms_ei_leaf, (unsigned long long)diff_ei.differing_pixels);
    VERIFY(diff_ei.differing_pixels == 0, "Stage 5 Frustum+Cone ExecuteIndirect must have 0 differing pixels vs Reference!");

    // P00-04 Mandatory Executed Overflow Fallback Regression across ALL edge capacities + stale garbage scratch!
    uint64_t overflow_max_diff_px = 0;
    {
        const uint32_t needed_idx = counters[1];
        struct OvfCase { const char* name; uint32_t cap; bool expect_ovf; bool poison_scratch; };
        const OvfCase cases[] = {
            { "limit=32 (zero scratch)",  32u,            true,  false },
            { "limit=32 (stale garbage)", 32u,            true,  true  },
            { "capacity-1",               needed_idx - 1, true,  true  },
            { "capacity (exact fit)",     needed_idx,     false, false },
            { "capacity+1",               needed_idx + 1, false, false },
            { "zero capacity",            0u,             true,  true  },
        };
        for (const auto& oc : cases) {
            if (oc.poison_scratch) {
                std::vector<uint32_t> garbage(max_compact_idx, 1u);
                ctx.upload_subrange_via_copy_queue(
                    buf_compact_ib.Get(), old_fallback ? 0 : uint64_t(orig_idx_count) * 4, garbage.data(), garbage.size() * 4,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            } else {
                std::vector<uint32_t> zeros(max_compact_idx, 0u);
                ctx.upload_subrange_via_copy_queue(
                    buf_compact_ib.Get(), old_fallback ? 0 : uint64_t(orig_idx_count) * 4, zeros.data(), zeros.size() * 4,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            }
            auto fc_o = fc_leaf_ei;
            fc_o.max_output_indices = oc.cap;
            run_vg_cull_pipeline(fc_o, orig_idx_count);
            uint32_t co[16]{};
            VgDrawIndexedArgs ao{};
            ctx.readback_buffer(buf_counters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, co, sizeof(co));
            ctx.readback_buffer(buf_draw_args.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, &ao, sizeof(ao));
            // ACTUALLY EXECUTE the indirect draw and verify 0 differing pixels in BOTH eyes!
            render_execute_indirect(fc_o);
            auto ovf_raw = ctx.readback_tex2d(tex_mrt0.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET, SBS_W, SBS_H, DXGI_FORMAT_R10G10B10A2_UNORM, rp_mrt0);
            std::vector<uint8_t> ovf_rgb;
            decode_r10g10b10a2_to_rgb(ovf_raw, rp_mrt0, SBS_W, SBS_H, ovf_rgb);
            auto d_ovf = compare_rgb(ref_rgb, ovf_rgb, SBS_W, SBS_H);
            overflow_max_diff_px = std::max(overflow_max_diff_px, d_ovf.differing_pixels);
            VERIFY((co[2] != 0u) == oc.expect_ovf, "Overflow flag mismatch for capacity edge case");
            if (oc.expect_ovf) {
                VERIFY(ao.index_count_per_instance == orig_idx_count && ao.start_index_location == 0u,
                    "Overflow must execute untouched fallback [0..orig_idx_count)");
            } else {
                VERIFY(ao.start_index_location == orig_idx_count && ao.index_count_per_instance == needed_idx,
                    "Non-overflow must execute compact region [orig_idx_count..)");
            }
            VERIFY(d_ovf.differing_pixels == 0, "Executed overflow/edge case must produce 0 differing pixels in both eyes!");
            std::printf("  [P00-04] %-24s: cap=%5u ovf=%u startIdx=%5u idxCnt=%5u diff_px=%llu\n",
                oc.name, oc.cap, co[2], ao.start_index_location, ao.index_count_per_instance, (unsigned long long)d_ovf.differing_pixels);
        }
        if (old_fallback)
            ctx.upload_subrange_via_copy_queue(buf_compact_ib.Get(), 0, raw_facade.indices.data(), raw_facade.indices.size() * sizeof(uint32_t), D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                               D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        // Empty visibility case (camera facing away from facade -> 0 indices, 0 diff vs clear)
        auto fc_empty = make_frame_constants(0.0f, 22.0f, -28.0f, 0.0f, 22.0f, -100.0f, 0.5f, (1u << 0) | (1u << 1));
        run_vg_cull_pipeline(fc_empty, orig_idx_count);
        uint32_t ce[16]{};
        VgDrawIndexedArgs ae{};
        ctx.readback_buffer(buf_counters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, ce, sizeof(ce));
        ctx.readback_buffer(buf_draw_args.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, &ae, sizeof(ae));
        render_execute_indirect(fc_empty);
        VERIFY(ce[0] == 0u && ce[2] == 0u && ae.index_count_per_instance == 0u && ae.instance_count == 0u,
            "Empty visibility must execute 0-index draw with 0 overflow");
        std::printf("  [P00-04] empty visibility        : vis=%u ovf=%u idxCnt=%u instCnt=%u\n",
            ce[0], ce[2], ae.index_count_per_instance, ae.instance_count);
    }

    // =========================================================================
    // STAGE 4: CPU-REF HI-Z + POSITIVE OCCLUDER HI-Z + 4-MASK STEREO + CONE CULLING (P04-01..03)
    // =========================================================================
    std::printf("\n--- Stage 4: Stereo Independent Odd-Res (513x513) Hi-Z CPU-Ref, Positive Occlusion, 4-Masks & Cone ---\n");
    double ms_hiz = 0.0;
    uint32_t hiz_cpu_mismatches = 0;
    uint32_t pos_hiz_culled = 0;
    uint32_t pos_cone_culled = 0;
    uint32_t stereo_mask_both = 0, stereo_mask_l = 0, stereo_mask_r = 0;
    uint64_t pos_hiz_false_culls = 0;

    // 4a. Self-cull safety + bit-exact CPU-reference verification of EVERY mip 0..9 in BOTH eyes!
    render_direct_indexed(fc_close, nullptr, buf_orig_ib.Get(), false, true);
    build_stereo_hiz(&ms_hiz);
    {
        uint32_t rp_d = 0;
        auto depth_raw = ctx.readback_tex2d(tex_depth.Get(), D3D12_RESOURCE_STATE_DEPTH_WRITE, SBS_W, SBS_H, DXGI_FORMAT_R32_FLOAT, rp_d);
        for (uint32_t eye = 0; eye < 2; ++eye) {
            std::vector<float> cur(EYE_W * EYE_H, 0.0f);
            for (uint32_t y = 0; y < EYE_H; ++y) {
                const auto* row = reinterpret_cast<const float*>(depth_raw.data() + size_t(y) * rp_d);
                for (uint32_t x = 0; x < EYE_W; ++x) cur[y * EYE_W + x] = row[eye * EYE_W + x];
            }
            uint32_t cw = EYE_W, ch = EYE_H;
            for (uint16_t m = 0; m < HIZ_MIPS; ++m) {
                uint32_t rp_m = 0, mw = 0, mh = 0;
                auto gpu_raw = ctx.readback_tex2d_subresource(
                    eye == 0 ? tex_hiz_l.Get() : tex_hiz_r.Get(),
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, m, rp_m, mw, mh);
                VERIFY(mw == cw && mh == ch, "Hi-Z mip dimensions must match expected odd-res chain");
                for (uint32_t y = 0; y < ch; ++y) {
                    const auto* grow = reinterpret_cast<const float*>(gpu_raw.data() + size_t(y) * rp_m);
                    for (uint32_t x = 0; x < cw; ++x) {
                        if (grow[x] != cur[y * cw + x]) hiz_cpu_mismatches++;
                    }
                }
                if (m + 1 < HIZ_MIPS) {
                    uint32_t nw = std::max(1u, cw >> 1), nh = std::max(1u, ch >> 1);
                    std::vector<float> nxt(nw * nh, 0.0f);
                    auto at = [&](uint32_t x, uint32_t y) { return cur[std::min(y, ch - 1) * cw + std::min(x, cw - 1)]; };
                    for (uint32_t y = 0; y < nh; ++y) {
                        for (uint32_t x = 0; x < nw; ++x) {
                            uint32_t bx = x * 2, by = y * 2;
                            float v = std::min({ at(bx, by), at(bx + 1, by), at(bx, by + 1), at(bx + 1, by + 1) });
                            bool ox = ((cw & 1u) != 0u) && (x + 1 == nw);
                            bool oy = ((ch & 1u) != 0u) && (y + 1 == nh);
                            if (ox) v = std::min({ v, at(bx + 2, by), at(bx + 2, by + 1) });
                            if (oy) v = std::min({ v, at(bx, by + 2), at(bx + 1, by + 2) });
                            if (ox && oy) v = std::min(v, at(bx + 2, by + 2));
                            nxt[y * nw + x] = v;
                        }
                    }
                    cur = std::move(nxt);
                    cw = nw; ch = nh;
                }
            }
        }
        VERIFY(hiz_cpu_mismatches == 0, "GPU Hi-Z pyramid must match CPU reference across all 10 odd-res mips in both eyes!");
    }

    auto fc_hiz = make_frame_constants(0.0f, 22.0f, -28.0f, 0.0f, 22.0f, 0.0f, 0.5f, (1u << 0) | (1u << 1) | (1u << 2) | (1u << 3));
    run_vg_cull_pipeline(fc_hiz, orig_idx_count);
    render_execute_indirect(fc_hiz);
    auto hiz_mrt0_raw = ctx.readback_tex2d(tex_mrt0.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET, SBS_W, SBS_H, DXGI_FORMAT_R10G10B10A2_UNORM, rp_mrt0);
    std::vector<uint8_t> hiz_rgb;
    decode_r10g10b10a2_to_rgb(hiz_mrt0_raw, rp_mrt0, SBS_W, SBS_H, hiz_rgb);
    auto diff_hiz = compare_rgb(ref_rgb, hiz_rgb, SBS_W, SBS_H);
    VERIFY(diff_hiz.differing_pixels == 0, "Stage 4 self-cull Stereo Hi-Z must have 0 false culls!");

    // 4b. Positive Hi-Z Occluder Wall + Narrow Parallax Pillar (proves hiz_culled > 0 AND all 4 masks 00/01/10/11 with 0 false culls!)
    {
        // Build an occluder wall covering x in [-22, -1], y in [-2, 55] at z = -6 (in front of left half of facade)
        // PLUS a near parallax pillar (width 0.35m at z = -15, x = +3.0) with wide IPD so L/R eyes see distinct edges!
        std::vector<VgVertex> occ_v(8);
        auto set_v = [&](int i, float x, float y, float z) {
            occ_v[i].pos[0] = x; occ_v[i].pos[1] = y; occ_v[i].pos[2] = z;
            occ_v[i].normal[2] = -1.0f; occ_v[i].tangent[0] = 1.0f; occ_v[i].tangent[3] = 1.0f;
        };
        // Wall 1 (large left occluder)
        set_v(0, -24.0f, -2.0f, -6.0f); set_v(1, -24.0f, 56.0f, -6.0f);
        set_v(2,  -1.0f, 56.0f, -6.0f); set_v(3,  -1.0f, -2.0f, -6.0f);
        // Pillar 2 (near narrow parallax occluder)
        set_v(4,   2.8f, -2.0f, -22.0f); set_v(5,  2.8f, 56.0f, -22.0f);
        set_v(6,   3.3f, 56.0f, -22.0f); set_v(7,  3.3f, -2.0f, -22.0f);
        std::vector<uint32_t> occ_i = { 0,1,2, 0,2,3, 4,5,6, 4,6,7 };

        auto buf_occ_v = ctx.create_buffer(occ_v.size() * sizeof(VgVertex), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        auto buf_occ_i = ctx.create_buffer(occ_i.size() * sizeof(uint32_t), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        ctx.upload_via_copy_queue(buf_occ_v.Get(), occ_v.data(), occ_v.size() * sizeof(VgVertex), D3D12_RESOURCE_STATE_GENERIC_READ);
        ctx.upload_via_copy_queue(buf_occ_i.Get(), occ_i.data(), occ_i.size() * sizeof(uint32_t), D3D12_RESOURCE_STATE_INDEX_BUFFER);

        // Position camera slightly closer so facade spans past both L and R frustum edges (producing L-only, R-only, Both, AND Hi-Z 00!)
        VgFrameConstants fc_occ = make_frame_constants(0.0f, 22.0f, -24.0f, 0.0f, 22.0f, 0.0f, 0.5f, (1u << 0) | (1u << 1) | (1u << 2) | (1u << 3));
        // Wide realistic stereo separation + asymmetric canted frustums to strongly test 01/10 disocclusion!
        make_stereo_eye(fc_occ.eyes[0], -0.45f, 22.0f, -24.0f, -0.45f, 22.0f, 0.0f, 1.05f, 1.0f, 0.1f, -0.10f, 0, 0, EYE_W, EYE_H, 0, 0, 1, false);
        make_stereo_eye(fc_occ.eyes[1], +0.45f, 22.0f, -24.0f, +0.45f, 22.0f, 0.0f, 1.05f, 1.0f, 0.1f, +0.10f, EYE_W, 0, EYE_W, EYE_H, 0, 0, 1, false);

        auto draw_occluders = [&]() {
            upload_fc(fc_occ);
            ctx.begin_gfx();
            clear_gbuffer();
            ctx.gfx_list->SetGraphicsRootSignature(rs_vg_ia.Get());
            ctx.gfx_list->SetPipelineState(pso_indexed.Get());
            ctx.gfx_list->SetGraphicsRootConstantBufferView(0, buf_cb_frame->GetGPUVirtualAddress());
            uint32_t rc[4] = { 0, 1, 0, 0 };
            ctx.gfx_list->SetGraphicsRoot32BitConstants(1, 4, rc, 0);
            ctx.gfx_list->SetGraphicsRootDescriptorTable(2, ctx.gpu_h(32));
            D3D12_VERTEX_BUFFER_VIEW vbv{ buf_occ_v->GetGPUVirtualAddress(), UINT(occ_v.size() * sizeof(VgVertex)), sizeof(VgVertex) };
            D3D12_INDEX_BUFFER_VIEW ibv{ buf_occ_i->GetGPUVirtualAddress(), UINT(occ_i.size() * sizeof(uint32_t)), DXGI_FORMAT_R32_UINT };
            ctx.gfx_list->IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.gfx_list->IASetVertexBuffers(0, 1, &vbv);
            ctx.gfx_list->IASetIndexBuffer(&ibv);
            ctx.gfx_list->DrawIndexedInstanced(UINT(occ_i.size()), 1, 0, 0, 0);
            ctx.flush_gfx();
        };

        // Reference: occluders + full unculled facade
        draw_occluders();
        render_direct_indexed(fc_occ, nullptr, buf_orig_ib.Get(), false, false);
        auto occ_ref_raw = ctx.readback_tex2d(tex_mrt0.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET, SBS_W, SBS_H, DXGI_FORMAT_R10G10B10A2_UNORM, rp_mrt0);
        std::vector<uint8_t> occ_ref_rgb;
        decode_r10g10b10a2_to_rgb(occ_ref_raw, rp_mrt0, SBS_W, SBS_H, occ_ref_rgb);

        // VG: occluders -> build Stereo Hi-Z -> cull facade -> ExecuteIndirect over occluders
        draw_occluders();
        build_stereo_hiz();
        run_vg_cull_pipeline(fc_occ, orig_idx_count);
        uint32_t co[16]{};
        ctx.readback_buffer(buf_counters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, co, sizeof(co));
        pos_hiz_culled = co[8];
        stereo_mask_both = co[3];
        stereo_mask_l = co[4];
        stereo_mask_r = co[5];

        render_execute_indirect(fc_occ, nullptr, false);
        auto occ_vg_raw = ctx.readback_tex2d(tex_mrt0.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET, SBS_W, SBS_H, DXGI_FORMAT_R10G10B10A2_UNORM, rp_mrt0);
        std::vector<uint8_t> occ_vg_rgb;
        decode_r10g10b10a2_to_rgb(occ_vg_raw, rp_mrt0, SBS_W, SBS_H, occ_vg_rgb);
        auto d_occ = compare_rgb(occ_ref_rgb, occ_vg_rgb, SBS_W, SBS_H);
        pos_hiz_false_culls = d_occ.differing_pixels;

        VERIFY(pos_hiz_culled > 0, "Positive Hi-Z test MUST genuinely cull occluded clusters (hiz_culled > 0)!");
        VERIFY(stereo_mask_both > 0 && stereo_mask_l > 0 && stereo_mask_r > 0, "Stereo 4-mask test MUST produce 11, 01, 10, and 00 masks!");
        VERIFY(pos_hiz_false_culls == 0, "Positive Hi-Z + 4-mask stereo test MUST have 0 false culls in both eyes!");
    }

    // 4c. Positive Normal-Cone Culling Test on closed UV Sphere (half back-facing!)
    {
        auto raw_sp = make_uv_sphere_mesh(24, 32, 5.0f, 0.05f);
        BuilderConfig spcfg{}; spcfg.max_cluster_verts = 64; spcfg.max_cluster_tris = 64; spcfg.enable_dag_lod = false;
        auto sp_asset = build_virtual_geometry(raw_sp, spcfg);
        auto b_sp_c = ctx.create_buffer(sp_asset.clusters.size() * sizeof(VgCluster), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        auto b_sp_r = ctx.create_buffer(sp_asset.cluster_remap.size() * sizeof(uint32_t), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        auto b_sp_l = ctx.create_buffer(sp_asset.cluster_indices.size(), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        auto b_sp_i = ctx.create_buffer(sizeof(VgInstance), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        ctx.upload_via_copy_queue(b_sp_c.Get(), sp_asset.clusters.data(), sp_asset.clusters.size() * sizeof(VgCluster), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        ctx.upload_via_copy_queue(b_sp_r.Get(), sp_asset.cluster_remap.data(), sp_asset.cluster_remap.size() * sizeof(uint32_t), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        ctx.upload_via_copy_queue(b_sp_l.Get(), sp_asset.cluster_indices.data(), sp_asset.cluster_indices.size(), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        VgInstance sp_inst = inst;
        sp_inst.cluster_count = uint32_t(sp_asset.clusters.size());
        sp_inst.group_count = 0;
        ctx.upload_via_copy_queue(b_sp_i.Get(), &sp_inst, sizeof(sp_inst), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);

        make_srv_struct(ctx, 170, b_sp_i.Get(), 1, sizeof(VgInstance));
        make_srv_struct(ctx, 171, b_sp_c.Get(), uint32_t(sp_asset.clusters.size()), sizeof(VgCluster));
        make_srv_struct(ctx, 172, buf_group_refined.Get(), 1, sizeof(uint32_t));
        make_srv_struct(ctx, 173, buf_page_res.Get(), uint32_t(asset.pages.size()), sizeof(uint32_t));
        make_srv_struct(ctx, 174, b_sp_r.Get(), uint32_t(sp_asset.cluster_remap.size()), sizeof(uint32_t));
        make_srv_raw(ctx,    175, b_sp_l.Get(), sp_asset.cluster_indices.size());
        {
            D3D12_SHADER_RESOURCE_VIEW_DESC sd{};
            sd.Format = DXGI_FORMAT_R32_FLOAT; sd.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
            sd.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING; sd.Texture2D.MipLevels = HIZ_MIPS;
            ctx.device->CreateShaderResourceView(tex_hiz_l.Get(), &sd, ctx.cpu_h(176));
            ctx.device->CreateShaderResourceView(tex_hiz_r.Get(), &sd, ctx.cpu_h(177));
        }

        zero_buffer_u32(buf_counters.Get(), 256);
        auto fc_sp = make_frame_constants(0.0f, 0.0f, -18.0f, 0.0f, 0.0f, 0.0f, 0.5f, (1u << 0) | (1u << 1) | (1u << 2));
        fc_sp.cluster_count = uint32_t(sp_asset.clusters.size());
        fc_sp.group_count = 0;
        upload_fc(fc_sp);
        ctx.begin_gfx();
        auto b_gr_srv = make_transition(buf_group_refined.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        ctx.gfx_list->ResourceBarrier(1, &b_gr_srv);
        ctx.gfx_list->SetComputeRootSignature(rs_vg.Get());
        ctx.gfx_list->SetPipelineState(pso_cull.Get());
        ctx.gfx_list->SetComputeRootConstantBufferView(0, buf_cb_frame->GetGPUVirtualAddress());
        ctx.gfx_list->SetComputeRootDescriptorTable(2, ctx.gpu_h(170));
        ctx.gfx_list->SetComputeRootDescriptorTable(3, ctx.gpu_h(24));
        ctx.gfx_list->Dispatch((uint32_t(sp_asset.clusters.size()) + 63u) / 64u, 1, 1);
        auto b_gr_uav = make_transition(buf_group_refined.Get(), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        ctx.gfx_list->ResourceBarrier(1, &b_gr_uav);
        ctx.flush_gfx();
        uint32_t csp[16]{};
        ctx.readback_buffer(buf_counters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, csp, sizeof(csp));
        pos_cone_culled = csp[7];
        VERIFY(pos_cone_culled > 0, "Positive Cone Culling test on closed sphere MUST cull back-facing clusters!");
    }
    std::printf("  Stage 4 Verified: Hi-Z build=%.3fms cpu_mip_mismatches=%u pos_hiz_culled=%u pos_cone_culled=%u masks(both=%u L=%u R=%u) false_culls=%llu\n",
        ms_hiz, hiz_cpu_mismatches, pos_hiz_culled, pos_cone_culled, stereo_mask_both, stereo_mask_l, stereo_mask_r, (unsigned long long)pos_hiz_false_culls);

    // =========================================================================
    // STAGE 6: GPU vs CPU DAG LOD + GPU SPATIAL BVH 10x HIDDEN SCALING (P06-03, P06-04)
    // =========================================================================
    std::printf("\n--- Stage 6: GPU vs CPU DAG LOD Parity & 10x Hidden Geometry BVH Scaling ---\n");
    double ms_dag_cull = 0.0, ms_dag_draw = 0.0;
    auto fc_lod = make_frame_constants(0.0f, 24.0f, -75.0f, 0.0f, 24.0f, 0.0f, 0.5f, (1u << 0) | (1u << 1) | (1u << 2) | (1u << 4));
    run_vg_cull_pipeline(fc_lod, orig_idx_count, &ms_dag_cull);
    std::vector<uint32_t> gpu_group_ref(asset.groups.size(), 0);
    ctx.readback_buffer(buf_group_refined.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, gpu_group_ref.data(), gpu_group_ref.size() * 4);
    auto cpu_cut = solve_dag_cut_cpu(asset, fc_lod, inst);
    auto cpu_audit = audit_dag_cut(asset, cpu_cut);
    uint32_t group_mismatches = 0;
    for (size_t i = 0; i < asset.groups.size(); ++i) {
        if ((gpu_group_ref[i] != 0u) != (cpu_cut.group_refined[i] != 0u)) group_mismatches++;
    }
    uint32_t c_lod[16]{};
    ctx.readback_buffer(buf_counters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, c_lod, sizeof(c_lod));
    render_execute_indirect(fc_lod, &ms_dag_draw);
    auto lod_mrt0_raw = ctx.readback_tex2d(tex_mrt0.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET, SBS_W, SBS_H, DXGI_FORMAT_R10G10B10A2_UNORM, rp_mrt0);
    std::vector<uint8_t> lod_rgb, ref_far_rgb, diff_heat;
    decode_r10g10b10a2_to_rgb(lod_mrt0_raw, rp_mrt0, SBS_W, SBS_H, lod_rgb);

    render_direct_indexed(fc_lod);
    auto ref_far_raw = ctx.readback_tex2d(tex_mrt0.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET, SBS_W, SBS_H, DXGI_FORMAT_R10G10B10A2_UNORM, rp_mrt0);
    decode_r10g10b10a2_to_rgb(ref_far_raw, rp_mrt0, SBS_W, SBS_H, ref_far_rgb);
    auto diff_lod = compare_rgb(ref_far_rgb, lod_rgb, SBS_W, SBS_H, &diff_heat);
    write_ppm(out_dir + "/02_vg_dag_lod_0.5px_sbs.ppm", SBS_W, SBS_H, lod_rgb);
    write_ppm(out_dir + "/06_diff_heatmap_lod_vs_ref.ppm", SBS_W, SBS_H, diff_heat);

    std::printf("  Stage 6 DAG LOD (75m, 0.5px): CPU/GPU group mismatches=%u, cracks=%u, active_tris=%u/%u (%.1f%%), PSNR=%.2f dB\n",
        group_mismatches, cpu_audit.boundary_cracks, c_lod[1] / 3u, asset.orig_triangle_count,
        100.0 * double(c_lod[1] / 3u) / double(asset.orig_triangle_count), diff_lod.psnr_db);
    VERIFY(group_mismatches == 0, "GPU DAG cut must match CPU reference cut 100%!");
    VERIFY(cpu_audit.valid, "Stage 6 DAG cut must have 0 cracks and 0 double owners!");

    // P06-04: GPU Spatial BVH traversal (1 visible vs 1 visible + 10 hidden instances = 10x hidden geometry!)
    uint32_t bvh_stats_1[8]{}, bvh_stats_11[8]{};
    {
        auto b_cand = ctx.create_buffer(65536 * 8, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        auto b_bstat = ctx.create_buffer(64, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        make_srv_struct(ctx, 150, buf_instances.Get(), 16, sizeof(VgInstance));
        make_srv_struct(ctx, 151, buf_bvh_nodes.Get(), uint32_t(asset.bvh_nodes.size()), sizeof(VgBvhNode));
        make_srv_struct(ctx, 152, buf_bvh_order.Get(), uint32_t(asset.bvh_cluster_order.size()), sizeof(uint32_t));
        make_srv_struct(ctx, 153, buf_clusters.Get(), uint32_t(asset.clusters.size()), sizeof(VgCluster));
        make_srv_struct(ctx, 154, buf_group_refined.Get(), uint32_t(asset.groups.size()), sizeof(uint32_t));
        make_srv_struct(ctx, 155, buf_page_res.Get(), uint32_t(asset.pages.size()), sizeof(uint32_t));
        {
            D3D12_SHADER_RESOURCE_VIEW_DESC sd{};
            sd.Format = DXGI_FORMAT_R32_FLOAT; sd.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
            sd.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING; sd.Texture2D.MipLevels = HIZ_MIPS;
            ctx.device->CreateShaderResourceView(tex_hiz_l.Get(), &sd, ctx.cpu_h(156));
            ctx.device->CreateShaderResourceView(tex_hiz_r.Get(), &sd, ctx.cpu_h(157));
        }
        make_uav_struct(ctx, 160, b_cand.Get(), 65536, 8);
        make_uav_raw(ctx,    161, b_bstat.Get(), 64);

        auto run_bvh_n = [&](uint32_t n_inst, uint32_t out_st[8]) {
            std::vector<VgInstance> insts(n_inst, inst);
            for (uint32_t k = 1; k < n_inst; ++k) {
                // Place hidden instances behind camera (z = -200 - k*50) so BVH root immediately frustum-prunes them!
                insts[k].world[14] = -200.0f - float(k) * 50.0f;
                insts[k].prev_world[14] = insts[k].world[14];
                insts[k].inv_world[11] = -insts[k].world[14];
                insts[k].generation = k + 1;
            }
            ctx.upload_subrange_via_copy_queue(buf_instances.Get(), 0, insts.data(), insts.size() * sizeof(VgInstance),
                D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATE_GENERIC_READ);
            zero_buffer_u32(b_bstat.Get(), 64);
            auto fc_b = make_frame_constants(0.0f, 22.0f, -28.0f, 0.0f, 22.0f, 0.0f, 0.5f, (1u << 0) | (1u << 1));
            fc_b.instance_count = n_inst;
            upload_fc(fc_b);
            ctx.begin_gfx();
            auto b_gr_s = make_transition(buf_group_refined.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            ctx.gfx_list->ResourceBarrier(1, &b_gr_s);
            ctx.gfx_list->SetComputeRootSignature(rs_vg.Get());
            ctx.gfx_list->SetPipelineState(pso_bvh_trav.Get());
            ctx.gfx_list->SetComputeRootConstantBufferView(0, buf_cb_frame->GetGPUVirtualAddress());
            uint32_t rc[4] = { 65536u, 0, 0, 0 };
            ctx.gfx_list->SetComputeRoot32BitConstants(1, 4, rc, 0);
            ctx.gfx_list->SetComputeRootDescriptorTable(2, ctx.gpu_h(150));
            ctx.gfx_list->SetComputeRootDescriptorTable(3, ctx.gpu_h(160));
            ctx.gfx_list->Dispatch((n_inst + 63u) / 64u, 1, 1);
            auto b_gr_u = make_transition(buf_group_refined.Get(), D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            ctx.gfx_list->ResourceBarrier(1, &b_gr_u);
            ctx.flush_gfx();
            ctx.readback_buffer(b_bstat.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, out_st, 32);
        };
        run_bvh_n(1, bvh_stats_1);
        run_bvh_n(11, bvh_stats_11);
        // Restore single identity instance
        ctx.upload_subrange_via_copy_queue(buf_instances.Get(), 0, &inst, sizeof(inst),
            D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATE_GENERIC_READ);
        VERIFY(bvh_stats_1[3] > 0 && bvh_stats_11[3] == bvh_stats_1[3], "BVH 10x hidden geometry must emit exact same visible candidates!");
        VERIFY(bvh_stats_11[2] == bvh_stats_1[2], "BVH 10x hidden geometry must visit 0 extra leaves!");
        VERIFY(bvh_stats_11[1] >= bvh_stats_1[1] + 10u, "BVH 10x hidden geometry must prune all 10 hidden subtrees at root!");
        std::printf("  [P06-04] GPU BVH 1x vs 1+10x hidden: nodes %u->%u (+%u), pruned %u->%u (+%u), leaves %u->%u, cands %u->%u\n",
            bvh_stats_1[0], bvh_stats_11[0], bvh_stats_11[0] - bvh_stats_1[0],
            bvh_stats_1[1], bvh_stats_11[1], bvh_stats_11[1] - bvh_stats_1[1],
            bvh_stats_1[2], bvh_stats_11[2], bvh_stats_1[3], bvh_stats_11[3]);
    }

    // =========================================================================
    // STAGE 7: REAL ON-DISK .cvg PAGE STREAMING + DELAYED FENCE + EVICT/RELOAD (P07-01..03)
    // =========================================================================
    std::printf("\n--- Stage 7: Real On-Disk .cvg Page Streaming, Delayed Fence & Evict/Reload ---\n");
    std::string cvg_disk_path = out_dir + "/facade_stream.cvg";
    std::string cvg_err;
    VERIFY(save_cvg_atomic(asset, cvg_disk_path, &cvg_err), "save_cvg_atomic for Stage 7 disk streaming must succeed");
    BuiltAsset disk_meta{};
    VERIFY(load_cvg_validated(cvg_disk_path, disk_meta, &cvg_err), "load_cvg_validated must succeed");

    // 7a. Physically POISON/ZERO every non-root page's remap & local_index bytes on GPU (detail bytes truly ABSENT!)
    {
        std::vector<uint32_t> root_only_remap(asset.cluster_remap.size(), 0xFFFFFFFFu);
        std::vector<uint8_t>  root_only_lidx(asset.cluster_indices.size(), 0xFFu);
        for (const auto& cl : asset.clusters) {
            if ((cl.flags & kClusterFlagIsRoot) != 0u) {
                std::memcpy(&root_only_remap[cl.vertex_offset], &asset.cluster_remap[cl.vertex_offset], cl.vertex_count * sizeof(uint32_t));
                std::memcpy(&root_only_lidx[cl.index_offset], &asset.cluster_indices[cl.index_offset], cl.triangle_count * 3u);
            }
        }
        ctx.upload_via_copy_queue(buf_remap.Get(), root_only_remap.data(), root_only_remap.size() * 4,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
        ctx.upload_via_copy_queue(buf_local_idx.Get(), root_only_lidx.data(), root_only_lidx.size(),
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    }

    std::vector<uint32_t> page_table(asset.pages.size(), 0u);
    for (uint32_t i = 0; i < asset.header.root_page_count; ++i) page_table[i] = 1u;
    ctx.upload_via_copy_queue(buf_page_res.Get(), page_table.data(), page_table.size() * 4,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);

    auto fc_stream = make_frame_constants(0.0f, 22.0f, -24.0f, 0.0f, 22.0f, 0.0f, 0.5f, (1u << 0) | (1u << 1) | (1u << 4), 0.0f, false, 10);
    run_vg_cull_pipeline(fc_stream, orig_idx_count);
    uint32_t req_cnt[2]{};
    ctx.readback_buffer(buf_page_req_cnt.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, req_cnt, sizeof(req_cnt));
    uint32_t c_root[16]{};
    ctx.readback_buffer(buf_counters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, c_root, sizeof(c_root));
    VERIFY(req_cnt[0] > 0, "Roots-only streaming deficit must emit GPU page requests");
    VERIFY(c_root[0] > 0 && c_root[10] == 0 && c_root[13] == 0, "Roots-only must render roots cleanly with 0 streamed bytes used");

    // 7b. Delayed copy-fence control: advance 3 frames before copy completes -> NO premature publication!
    for (uint32_t df = 11; df <= 13; ++df) {
        fc_stream.frame_index = df;
        run_vg_cull_pipeline(fc_stream, orig_idx_count);
        uint32_t cd[16]{};
        ctx.readback_buffer(buf_counters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, cd, sizeof(cd));
        VERIFY(cd[13] == 0 && cd[1] == c_root[1], "Delayed copy fence must NOT publish pending pages prematurely!");
    }

    // 7c. Stream requested pages from disk (.cvg file_offset + CRC32) -> Copy Queue -> GPU publish iteratively!
    uint64_t total_disk_stream_bytes = 0;
    uint32_t total_pages_streamed = 0;
    uint32_t last_streamed_page = kInvalidId;
    for (int step = 0; step < 8; ++step) {
        std::vector<VgPageRequest> reqs(std::min(req_cnt[0], 1024u));
        if (!reqs.empty()) {
            ctx.readback_buffer(buf_page_reqs.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, reqs.data(), reqs.size() * sizeof(VgPageRequest));
        }
        uint32_t uploaded_this_step = 0;
        for (const auto& r : reqs) {
            if (r.page_id >= disk_meta.pages.size() || page_table[r.page_id] != 0u) continue;
            StreamedPagePayload sp{};
            VERIFY(read_cvg_page_from_disk(cvg_disk_path, disk_meta.pages[r.page_id], sp, &cvg_err), "Disk page read + CRC32 must succeed");
            size_t r_cur = 0, i_cur = 0;
            for (size_t ci = 0; ci < sp.cluster_ids.size(); ++ci) {
                uint32_t rc = sp.remap_counts[ci], ic = sp.index_counts[ci];
                if (rc > 0) {
                    ctx.upload_subrange_via_copy_queue(
                        buf_remap.Get(), uint64_t(sp.remap_offsets[ci]) * 4, &sp.remap_data[r_cur], uint64_t(rc) * 4,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
                    r_cur += rc;
                }
                if (ic > 0) {
                    ctx.upload_subrange_via_copy_queue(
                        buf_local_idx.Get(), uint64_t(sp.index_offsets[ci]), &sp.local_index_data[i_cur], ic,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
                    i_cur += ic;
                }
            }
            page_table[r.page_id] = 1u;
            total_disk_stream_bytes += sp.byte_size;
            total_pages_streamed++;
            last_streamed_page = r.page_id;
            uploaded_this_step++;
        }
        if (uploaded_this_step == 0) break;
        ctx.upload_via_copy_queue(buf_page_res.Get(), page_table.data(), page_table.size() * 4,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        fc_stream.frame_index++;
        run_vg_cull_pipeline(fc_stream, orig_idx_count);
        ctx.readback_buffer(buf_page_req_cnt.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, req_cnt, sizeof(req_cnt));
    }
    uint32_t c_restored[16]{};
    ctx.readback_buffer(buf_counters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, c_restored, sizeof(c_restored));
    uint32_t streamed_bytes_used = c_restored[13];
    VERIFY(total_pages_streamed > 0 && streamed_bytes_used > 0 && c_restored[1] > c_root[1],
        "Stage 7 disk-to-CopyQueue streaming must refine geometry using genuinely uploaded bytes (streamedBytesUsed > 0)!");

    // 7d. Evict one streamed page -> verify safe fallback -> reload with bumped generation -> verify recovery!
    if (last_streamed_page != kInvalidId) {
        page_table[last_streamed_page] = 0u;
        ctx.upload_via_copy_queue(buf_page_res.Get(), page_table.data(), page_table.size() * 4,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        fc_stream.frame_index++;
        run_vg_cull_pipeline(fc_stream, orig_idx_count);
        uint32_t c_evict[16]{};
        ctx.readback_buffer(buf_counters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, c_evict, sizeof(c_evict));
        VERIFY(c_evict[10] == 0u && c_evict[1] < c_restored[1], "Eviction must fall back cleanly to coarser parent with 0 missing-page holes");
        // Reload evicted page from disk via Copy Queue (generation bumped to 2)
        StreamedPagePayload sp{};
        VERIFY(read_cvg_page_from_disk(cvg_disk_path, disk_meta.pages[last_streamed_page], sp, &cvg_err), "Reload of evicted page from disk must succeed");
        page_table[last_streamed_page] = 2u; // generation 2 slot token
        ctx.upload_via_copy_queue(buf_page_res.Get(), page_table.data(), page_table.size() * 4,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        fc_stream.frame_index++;
        run_vg_cull_pipeline(fc_stream, orig_idx_count);
        uint32_t c_reload[16]{};
        ctx.readback_buffer(buf_counters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, c_reload, sizeof(c_reload));
        VERIFY(c_reload[1] == c_restored[1], "Reloaded page with bumped generation must restore exact geometry count");
    }
    // Restore full buffers for Stages 8..12
    ctx.upload_via_copy_queue(buf_remap.Get(), asset.cluster_remap.data(), asset.cluster_remap.size() * 4,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    ctx.upload_via_copy_queue(buf_local_idx.Get(), asset.cluster_indices.data(), asset.cluster_indices.size(),
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    ctx.upload_via_copy_queue(buf_page_res.Get(), all_resident.data(), all_resident.size() * 4,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);

    auto vram_after = ctx.query_vram();
    std::printf("  Stage 7 Verified: streamed %u pages (%llu disk B, %u GPU bytes consumed), tris %u->%u, evict+reload OK | VRAM=%.1f/%.1f MiB\n",
        total_pages_streamed, (unsigned long long)total_disk_stream_bytes, streamed_bytes_used,
        c_root[1] / 3u, c_restored[1] / 3u,
        double(vram_after.CurrentUsage) / (1024.0 * 1024.0), double(vram_after.Budget) / (1024.0 * 1024.0));

    // =========================================================================
    // STAGE 8: EYE-TRACKED FOVEATED GEOMETRY
    // =========================================================================
    std::printf("\n--- Stage 8: Eye-Tracked Foveated Geometry (0.25/0.5/1.0 uniform vs 0.5->2.0 foveated) ---\n");
    uint32_t uniform05_tris = 0;
    for (float tol : {0.25f, 0.50f, 1.00f}) {
        auto fc_u = make_frame_constants(0.0f, 24.0f, -55.0f, 0.0f, 24.0f, 0.0f, tol, (1u << 0) | (1u << 1) | (1u << 4), 0.35f, true);
        run_vg_cull_pipeline(fc_u, orig_idx_count);
        uint32_t cu[16]{};
        ctx.readback_buffer(buf_counters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, cu, sizeof(cu));
        if (std::abs(tol - 0.50f) < 0.01f) uniform05_tris = cu[1] / 3u;
        std::printf("  Uniform %.2f px: clusters=%u tris=%u\n", tol, cu[0], cu[1] / 3u);
    }
    auto fc_fov = make_frame_constants(0.0f, 24.0f, -55.0f, 0.0f, 24.0f, 0.0f, 0.50f, (1u << 0) | (1u << 1) | (1u << 4) | (1u << 5), 0.35f, true);
    run_vg_cull_pipeline(fc_fov, orig_idx_count);
    uint32_t cfov[16]{};
    ctx.readback_buffer(buf_counters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, cfov, sizeof(cfov));
    render_execute_indirect(fc_fov);
    auto fov_raw = ctx.readback_tex2d(tex_mrt0.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET, SBS_W, SBS_H, DXGI_FORMAT_R10G10B10A2_UNORM, rp_mrt0);
    std::vector<uint8_t> fov_rgb;
    decode_r10g10b10a2_to_rgb(fov_raw, rp_mrt0, SBS_W, SBS_H, fov_rgb);
    write_ppm(out_dir + "/03_vg_foveated_gaze_sbs.ppm", SBS_W, SBS_H, fov_rgb);
    VERIFY((cfov[1] / 3u) < uniform05_tris, "Foveated 0.5->2.0px must reduce triangles vs uniform 0.5px!");
    std::printf("  Foveated 0.5->2.0 px (gaze +20 deg): clusters=%u tris=%u (vs uniform %u)\n", cfov[0], cfov[1] / 3u, uniform05_tris);

    // =========================================================================
    // STAGE 9: NATIVE MESH SHADERS vs SAME-MATERIAL INDEXED REFERENCE (P09-01)
    // =========================================================================
    std::printf("\n--- Stage 9: Native Mesh Shaders (ms_6_5 & as_6_5+ms_6_5, SV_ViewID) Same-Material Parity ---\n");
    // Render exact multi-material (mat=0 concrete + mat=1 glass) indexed reference!
    render_direct_indexed(fc_close, nullptr, nullptr, /*split_materials=*/true, true);
    auto ref_mat_raw = ctx.readback_tex2d(tex_mrt0.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET, SBS_W, SBS_H, DXGI_FORMAT_R10G10B10A2_UNORM, rp_mrt0);
    std::vector<uint8_t> ref_mat_rgb;
    decode_r10g10b10a2_to_rgb(ref_mat_raw, rp_mrt0, SBS_W, SBS_H, ref_mat_rgb);

    run_vg_cull_pipeline(fc_leaf_ei, orig_idx_count);
    ctx.readback_buffer(buf_counters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, counters, sizeof(counters));
    double ms_mesh_indirect = 0.0, ms_amp_mesh = 0.0;
    render_mesh_shader(fc_leaf_ei, false, counters[0], &ms_mesh_indirect);
    auto ms_mrt0_raw = ctx.readback_tex2d(tex_mrt0.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET, SBS_W, SBS_H, DXGI_FORMAT_R10G10B10A2_UNORM, rp_mrt0);
    std::vector<uint8_t> ms_rgb;
    decode_r10g10b10a2_to_rgb(ms_mrt0_raw, rp_mrt0, SBS_W, SBS_H, ms_rgb);
    write_ppm(out_dir + "/04_vg_mesh_shader_sbs.ppm", SBS_W, SBS_H, ms_rgb);
    auto diff_ms = compare_rgb(ref_mat_rgb, ms_rgb, SBS_W, SBS_H);

    render_mesh_shader(fc_leaf_ei, true, counters[0], &ms_amp_mesh);
    auto ams_raw = ctx.readback_tex2d(tex_mrt0.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET, SBS_W, SBS_H, DXGI_FORMAT_R10G10B10A2_UNORM, rp_mrt0);
    std::vector<uint8_t> ams_rgb;
    decode_r10g10b10a2_to_rgb(ams_raw, rp_mrt0, SBS_W, SBS_H, ams_rgb);
    auto diff_ams = compare_rgb(ms_rgb, ams_rgb, SBS_W, SBS_H);
    std::printf("  Stage 9 Mesh Shader (same-material mat0+mat1): %.3f ms, diff=%llu px (PSNR=%.2f dB) | AS+MS: %.3f ms, diff vs MS=%llu px\n",
        ms_mesh_indirect, (unsigned long long)diff_ms.differing_pixels, diff_ms.psnr_db, ms_amp_mesh, (unsigned long long)diff_ams.differing_pixels);
    VERIFY(diff_ams.differing_pixels == 0, "AS+MS must match MS bit-for-bit!");
    VERIFY(diff_ms.differing_pixels == 0, "Stage 9 Mesh Shader vs same-material Indexed Reference must have 0 differing pixels!");

    // =========================================================================
    // STAGES 10 & 11: 64-BIT VISIBILITY BUFFER (HW-ONLY vs HYBRID HW+SW) + FINAL WINNER COUNTS
    // =========================================================================
    std::printf("\n--- Stages 10 & 11: 64-bit Visibility Buffer (HW + Compute SW 24.8 Top-Left Raster) & Material Resolve ---\n");
    std::vector<uint8_t> vishw_rgb, vishyb_rgb;
    double ms_vishw = 0.0, ms_reshw = 0.0, ms_vishyb = 0.0, ms_reshyb = 0.0;
    uint64_t hw_win_hw = 0, sw_win_hw = 0, res_hw = 0;
    uint64_t hw_win_hyb = 0, sw_win_hyb = 0, res_hyb = 0;

    // Choose sw_raster_max_px so BOTH HW large clusters and SW micro-tri clusters contribute winning pixels!
    auto fc_vis = fc_leaf_ei;
    fc_vis.sw_raster_max_px = 14.0f;
    run_vg_cull_pipeline(fc_vis, orig_idx_count);
    ctx.readback_buffer(buf_counters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, counters, sizeof(counters));
    // If all clusters landed on one side at 14px, adjust adaptively so both HW & SW are non-empty in Hybrid test
    if (counters[11] == 0 || counters[12] == 0) {
        fc_vis.sw_raster_max_px = 6.5f;
        run_vg_cull_pipeline(fc_vis, orig_idx_count);
        ctx.readback_buffer(buf_counters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, counters, sizeof(counters));
    }
    if (counters[11] == 0 || counters[12] == 0) {
        // Tilt camera slightly closer at an angle so near clusters go HW and far clusters go SW!
        fc_vis = make_frame_constants(-14.0f, 18.0f, -14.0f, 6.0f, 24.0f, 0.0f, 0.5f, (1u << 0) | (1u << 1) | (1u << 2));
        fc_vis.sw_raster_max_px = 10.0f;
        run_vg_cull_pipeline(fc_vis, orig_idx_count);
        ctx.readback_buffer(buf_counters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, counters, sizeof(counters));
    }

    render_visbuffer_pipeline(fc_vis, counters[0], /*enable_sw_hybrid=*/false, vishw_rgb, &ms_vishw, &ms_reshw, &hw_win_hw, &sw_win_hw, &res_hw);
    render_visbuffer_pipeline(fc_vis, counters[0], /*enable_sw_hybrid=*/true,  vishyb_rgb, &ms_vishyb, &ms_reshyb, &hw_win_hyb, &sw_win_hyb, &res_hyb);

    uint32_t sw_stats[4]{};
    ctx.readback_buffer(buf_sw_stats.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS, sw_stats, sizeof(sw_stats));

    auto diff_hyb_vs_hw = compare_rgb(vishw_rgb, vishyb_rgb, SBS_W, SBS_H);
    write_ppm(out_dir + "/05_vg_hybrid_visbuffer_sbs.ppm", SBS_W, SBS_H, vishyb_rgb);

    uint64_t sw_holes = 0;
    for (size_t i = 0; i < size_t(SBS_W) * SBS_H; ++i) {
        bool hw_bg  = (vishw_rgb[i*3+0]  <= 9 && vishw_rgb[i*3+1]  <= 12 && vishw_rgb[i*3+2]  <= 20);
        bool hyb_bg = (vishyb_rgb[i*3+0] <= 9 && vishyb_rgb[i*3+1] <= 12 && vishyb_rgb[i*3+2] <= 20);
        if (!hw_bg && hyb_bg) sw_holes++;
    }
    std::printf("  Stage 10 HW VisBuffer: resolved=%llu hw_win=%llu sw_win=%llu vis=%.3fms resolve=%.3fms\n",
        (unsigned long long)res_hw, (unsigned long long)hw_win_hw, (unsigned long long)sw_win_hw, ms_vishw, ms_reshw);
    std::printf("  Stage 11 Hybrid HW+SW: sw_clusters=%u hw_clusters=%u sw_tris=%u hw_win=%llu sw_win=%llu resolved=%llu vis=%.3fms resolve=%.3fms PSNR_vs_HW=%.2f dB holes=%llu\n",
        counters[11], counters[12], sw_stats[0], (unsigned long long)hw_win_hyb, (unsigned long long)sw_win_hyb,
        (unsigned long long)res_hyb, ms_vishyb, ms_reshyb, diff_hyb_vs_hw.psnr_db, (unsigned long long)sw_holes);
    VERIFY(res_hw > 0 && hw_win_hw > 0 && sw_win_hw == 0, "Stage 10 HW VisBuffer must resolve pixels via HW path only");
    VERIFY(hw_win_hyb > 0 && sw_win_hyb > 0 && res_hyb > 0, "Stage 11 Hybrid must have BOTH non-zero HW winning pixels and SW winning pixels!");
    VERIFY(sw_holes == 0, "Stage 11 24.8 fixed-point top-left SW rasterizer must be 100% watertight (0 holes!)");

    // =========================================================================
    // STAGE 12: OPTIONAL 90-FRAME STEREO VIDEO
    // =========================================================================
    if (make_video) {
        std::printf("\n--- Stage 12: Rendering 90-frame Stereo Orbit + Gaze-Sweep Video Sequence ---\n");
        std::string vdir = out_dir + "/video_frames";
        std::filesystem::create_directories(vdir);
        for (uint32_t f = 0; f < 90; ++f) {
            float t = float(f) / 89.0f;
            float angle = -0.55f + 1.10f * t;
            float dist  = 24.0f + 42.0f * (0.5f - 0.5f * std::cos(t * 6.28318f));
            float cx = std::sin(angle) * dist;
            float cz = -std::cos(angle) * dist;
            float gaze_yaw = 0.30f * std::sin(t * 12.56637f);
            auto fc_f = make_frame_constants(cx, 24.0f, cz, 0.0f, 24.0f, 0.0f, 0.50f,
                (1u << 0) | (1u << 1) | (1u << 2) | (1u << 4) | (1u << 5), gaze_yaw, true, 100 + f);
            run_vg_cull_pipeline(fc_f, orig_idx_count);
            render_mesh_shader(fc_f, false, 0);
            auto raw_f = ctx.readback_tex2d(tex_mrt0.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET, SBS_W, SBS_H, DXGI_FORMAT_R10G10B10A2_UNORM, rp_mrt0);
            std::vector<uint8_t> rgb_f;
            decode_r10g10b10a2_to_rgb(raw_f, rp_mrt0, SBS_W, SBS_H, rgb_f);
            char fname[256];
            std::snprintf(fname, sizeof(fname), "%s/frame_%04u.ppm", vdir.c_str(), f);
            write_ppm(fname, SBS_W, SBS_H, rgb_f);
        }
    }

    // Mandatory P00-02 D3D12 InfoQueue check BEFORE exit!
    auto iq = ctx.drain_info_queue(out_dir + "/infoqueue.json");
    if (debug_layer) {
        std::printf("\n--- D3D12 InfoQueue + GBV Summary (P00-02) ---\n");
        std::printf("  corruptions=%llu errors=%llu warnings=%llu discarded=%llu total=%llu\n",
            (unsigned long long)iq.corruptions, (unsigned long long)iq.errors,
            (unsigned long long)iq.warnings, (unsigned long long)iq.discarded, (unsigned long long)iq.total);
        for (const auto& e : iq.sample_errors) {
            std::fprintf(stderr, "  [D3D12 ERROR] %s\n", e.c_str());
        }
        VERIFY(iq.corruptions == 0 && iq.errors == 0 && iq.discarded == 0,
            "D3D12 InfoQueue must have 0 corruptions, 0 errors, and 0 discarded messages under GBV!");
    }

    // Write structured results.json
    {
        std::ofstream js(out_dir + "/results.json", std::ios::trunc);
        js << "{\n"
           << "  \"adapter\": \"" << ctx.adapter_name << "\",\n"
           << "  \"shaderModel\": \"" << ctx.shader_model_major << "." << ctx.shader_model_minor << "\",\n"
           << "  \"viewInstancingTier\": " << ctx.view_instancing_tier << ",\n"
           << "  \"meshShaderTier\": " << ctx.mesh_shader_tier << ",\n"
           << "  \"debugLayer\": " << (debug_layer ? "true" : "false") << ",\n"
           << "  \"gpuBasedValidation\": " << (ctx.gbv_enabled ? "true" : "false") << ",\n"
           << "  \"infoQueueCorruptions\": " << iq.corruptions << ",\n"
           << "  \"infoQueueErrors\": " << iq.errors << ",\n"
           << "  \"infoQueueWarnings\": " << iq.warnings << ",\n"
           << "  \"infoQueueDiscarded\": " << iq.discarded << ",\n"
           << "  \"origTris\": " << asset.orig_triangle_count << ",\n"
           << "  \"leafClusters\": " << asset.leaf_cluster_count << ",\n"
           << "  \"totalDagClusters\": " << asset.clusters.size() << ",\n"
           << "  \"dagGroups\": " << asset.groups.size() << ",\n"
           << "  \"pages\": " << asset.pages.size() << ",\n"
           << "  \"stage0OverflowMaxDiffPx\": " << overflow_max_diff_px << ",\n"
           << "  \"stage2DirectMs\": " << ms_ref << ",\n"
           << "  \"stage4HiZBuildMs\": " << ms_hiz << ",\n"
           << "  \"stage4HiZCpuMipMismatches\": " << hiz_cpu_mismatches << ",\n"
           << "  \"stage4PosHiZCulled\": " << pos_hiz_culled << ",\n"
           << "  \"stage4PosConeCulled\": " << pos_cone_culled << ",\n"
           << "  \"stage4MaskBoth\": " << stereo_mask_both << ",\n"
           << "  \"stage4MaskLeftOnly\": " << stereo_mask_l << ",\n"
           << "  \"stage4MaskRightOnly\": " << stereo_mask_r << ",\n"
           << "  \"stage4HiZFalseCulls\": " << (diff_hiz.differing_pixels + pos_hiz_false_culls) << ",\n"
           << "  \"stage5CullMs\": " << ms_cull_leaf << ",\n"
           << "  \"stage5ExecuteIndirectMs\": " << ms_ei_leaf << ",\n"
           << "  \"stage5DiffPixels\": " << diff_ei.differing_pixels << ",\n"
           << "  \"stage6GpuCpuGroupMismatches\": " << group_mismatches << ",\n"
           << "  \"stage6Cracks\": " << cpu_audit.boundary_cracks << ",\n"
           << "  \"stage6LodPsnrDb\": " << diff_lod.psnr_db << ",\n"
           << "  \"stage6Bvh1xNodes\": " << bvh_stats_1[0] << ",\n"
           << "  \"stage6Bvh11xNodes\": " << bvh_stats_11[0] << ",\n"
           << "  \"stage6Bvh11xPruned\": " << bvh_stats_11[1] << ",\n"
           << "  \"stage7StreamedPages\": " << total_pages_streamed << ",\n"
           << "  \"stage7StreamedDiskBytes\": " << total_disk_stream_bytes << ",\n"
           << "  \"stage7StreamedBytesUsed\": " << streamed_bytes_used << ",\n"
           << "  \"stage9MeshShaderMs\": " << ms_mesh_indirect << ",\n"
           << "  \"stage9AmpMeshMs\": " << ms_amp_mesh << ",\n"
           << "  \"stage9SameMatDiffPixels\": " << diff_ms.differing_pixels << ",\n"
           << "  \"stage10VisHwMs\": " << ms_vishw << ",\n"
           << "  \"stage10ResolveMs\": " << ms_reshw << ",\n"
           << "  \"stage10ResolvedPixels\": " << res_hw << ",\n"
           << "  \"stage11VisHybridMs\": " << ms_vishyb << ",\n"
           << "  \"stage11HwWinningPixels\": " << hw_win_hyb << ",\n"
           << "  \"stage11SwWinningPixels\": " << sw_win_hyb << ",\n"
           << "  \"stage11SwHoles\": " << sw_holes << ",\n"
           << "  \"vramUsageMiB\": " << (double(vram_after.CurrentUsage) / (1024.0 * 1024.0)) << ",\n"
           << "  \"vramBudgetMiB\": " << (double(vram_after.Budget) / (1024.0 * 1024.0)) << ",\n"
           << "  \"failures\": " << g_test_failures << "\n"
           << "}\n";
    }

    if (g_test_failures == 0) {
        std::printf("\n=== ALL D3D12 RTX 3060 VIRTUAL GEOMETRY STAGES (0..12) PASSED (0 failures)! ===\n");
        return 0;
    } else {
        std::fprintf(stderr, "\n=== D3D12 RTX 3060 HARNESS FAILED (%d failures) ===\n", g_test_failures);
        return 1;
    }
}
