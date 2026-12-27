// vg_giant_view -- a file of vg_giant's drawn for both eyes, out of a pool of pages of a fixed size, and what a frame of it
// costs the processor and the graphics card (rust/shaders/hlsl/vg_giant.hlsl). No window.
//
//     vg_giant_view <file> [--pool <MB>] [--size <w> <h>] [--error <px>] [--copies <n>] [--colours] [--flat] [--turn <degrees>] [--shots <prefix>] [--debug]
//
// It looks from far away, from close by and from right at the surface, each until nothing is missing any more, and then
// flies from the first to the last with whatever is there.
#define NOMINMAX
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <d3d12.h>
#include <dxgi1_6.h>
#include <wrl/client.h>

#include "vg_giant_page.hpp"

#include <algorithm>
#include <array>
#include <atomic>
#include <cmath>
#include <condition_variable>
#include <cstdio>
#include <cstring>
#include <deque>
#include <fstream>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

using Microsoft::WRL::ComPtr;

namespace {

#define OK(expr) do { const HRESULT hr_ = (expr); if (FAILED(hr_)) { std::fprintf(stderr, "%s:%d: %s: 0x%08X\n", __FILE__, __LINE__, #expr, unsigned(hr_)); std::exit(2); } } while (0)

constexpr uint32_t kFrames = 2, kRounds = 9, kFeedback = 1 << 16, kQueue = 1 << 21, kGroups = 1 << 17, kVisible = 1 << 18;
constexpr uint32_t kLoads = 64;              // pages a frame
constexpr uint32_t kCounterBytes = 64;
constexpr DXGI_FORMAT kColor = DXGI_FORMAT_R8G8B8A8_UNORM;

double now() {
    LARGE_INTEGER t, f;
    QueryPerformanceCounter(&t), QueryPerformanceFrequency(&f);
    return double(t.QuadPart) * 1000 / double(f.QuadPart);
}

struct Constants {
    float clip[2][16];
    float planes[10][4];
    float eye[2][4];
    float right[4], up[4], ahead[4], held[4];
    float step;
    uint32_t stamp, how, roots;
    uint32_t instances, queue_room, group_room, visible_room;
    uint32_t feedback_room, unused[3];
};

struct Vec {
    float x, y, z;
    Vec operator+(Vec o) const { return {x + o.x, y + o.y, z + o.z}; }
    Vec operator-(Vec o) const { return {x - o.x, y - o.y, z - o.z}; }
    Vec operator*(float s) const { return {x * s, y * s, z * s}; }
};
float dot(Vec a, Vec b) { return a.x * b.x + a.y * b.y + a.z * b.z; }
Vec cross(Vec a, Vec b) { return {a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x}; }
Vec unit(Vec a) { return a * (1 / std::sqrt(dot(a, a))); }

// Reverse depth, no far plane; `half`: the tangent of half the field of view, up and down.
void look(Constants& c, Vec at, Vec to, float half, float aspect, float apart, float nearest, float error_px, float height) {
    const Vec f = unit(to - at), r = unit(cross(f, {0, 1, 0})), u = cross(r, f);
    for (int e = 0; e < 2; ++e) {
        const Vec eye = at + r * (e ? apart / 2 : -apart / 2);
        const float sx = 1 / (half * aspect), sy = 1 / half;
        const Vec rows[4] = {r * sx, u * sy, {0, 0, 0}, f};
        const float last[4] = {-dot(r, eye) * sx, -dot(u, eye) * sy, nearest, -dot(f, eye)};
        for (int k = 0; k < 4; ++k) c.clip[e][k] = rows[k].x, c.clip[e][4 + k] = rows[k].y, c.clip[e][8 + k] = rows[k].z, c.clip[e][12 + k] = last[k];
        const auto plane = [&](int i, Vec n, float d) {
            const float s = 1 / std::sqrt(dot(n, n));
            const float p[4] = {n.x * s, n.y * s, n.z * s, d * s};
            std::memcpy(c.planes[e * 5 + i], p, 16);
        };
        plane(0, rows[3] + rows[0], last[3] + last[0]), plane(1, rows[3] - rows[0], last[3] - last[0]);
        plane(2, rows[3] + rows[1], last[3] + last[1]), plane(3, rows[3] - rows[1], last[3] - last[1]);
        plane(4, rows[3], last[3] - nearest);
        c.eye[e][0] = eye.x, c.eye[e][1] = eye.y, c.eye[e][2] = eye.z;
    }
    const auto put = [](float (&to)[4], Vec v, float w) { to[0] = v.x, to[1] = v.y, to[2] = v.z, to[3] = w; };
    put(c.right, r, half * aspect), put(c.up, u, half), put(c.ahead, f, 0), put(c.held, at, apart / 2);
    c.eye[0][3] = error_px * 2 * half / height, c.eye[1][3] = nearest;
}

// ---- the pages: what is in the pool, and how it comes there

struct Reader {
    HANDLE file = INVALID_HANDLE_VALUE;
    std::vector<uint64_t> begins;            // of every page in the file, and the end of the last
    std::atomic<uint64_t> bytes_read{0}, unpacking{0};   // microseconds
    std::mutex lock;
    std::condition_variable some;
    std::deque<uint32_t> asked;
    std::vector<std::pair<uint32_t, std::vector<uint8_t>>> read;
    bool over = false;
    std::vector<std::thread> threads;
    void start(int n) {
        for (int i = 0; i < n; ++i)
            threads.emplace_back([this] {
                for (;;) {
                    uint32_t page;
                    {
                        std::unique_lock<std::mutex> hold(lock);
                        some.wait(hold, [&] { return over || !asked.empty(); });
                        if (over) return;
                        page = asked.front();
                        asked.pop_front();
                    }
                    std::vector<uint8_t> bytes(CVR_VGG_PAGE);
                    std::vector<uint8_t> packed(size_t(begins[page + 1] - begins[page]));
                    const bool there = get(begins[page], packed.data(), packed.size());
                    const double begin = now();
                    if (!there || !vg_page::unpack(packed.data(), packed.size(), reinterpret_cast<uint32_t*>(bytes.data()))) std::fprintf(stderr, "page %u cannot be read\n", page), std::exit(2);
                    unpacking += uint64_t((now() - begin) * 1000), bytes_read += packed.size();
                    std::lock_guard<std::mutex> hold(lock);
                    read.emplace_back(page, std::move(bytes));
                }
            });
    }
    bool get(uint64_t at, void* to, size_t bytes) const {
        for (uint8_t* p = static_cast<uint8_t*>(to); bytes;) {
            OVERLAPPED o{};
            o.Offset = DWORD(at), o.OffsetHigh = DWORD(at >> 32);
            DWORD got = 0;
            if (!ReadFile(file, p, DWORD(std::min<size_t>(bytes, 1u << 28)), &got, &o) || !got) return false;
            at += got, p += got, bytes -= got;
        }
        return true;
    }
    void stop() {
        {
            std::lock_guard<std::mutex> hold(lock);
            over = true;
        }
        some.notify_all();
        for (std::thread& t : threads) t.join();
    }
};

struct Residency {
    enum : uint8_t { kAbsent, kAsked, kRead, kThere };
    const std::vector<uint32_t>*first = nullptr, *on = nullptr;
    std::vector<uint8_t> state;
    std::vector<uint32_t> place, used, holders;   // `holders`: pages in the pool that depend on it
    std::vector<uint32_t> free, there;
    std::vector<std::pair<uint32_t, std::vector<uint8_t>>> ready;
    uint64_t loaded = 0, evicted = 0, starved = 0;
    size_t pending = 0;
    void begin(uint32_t pages, uint32_t places) {
        state.assign(pages, kAbsent), place.assign(pages, 0), used.assign(pages, 0), holders.assign(pages, 0);
        for (uint32_t i = places; i-- > 0;) free.push_back(i);
    }
    // With all it depends on, which has to be there before it.
    void ask(uint32_t page, uint32_t stamp, std::vector<uint32_t>& out) {
        std::vector<uint32_t> stack{page};
        while (!stack.empty()) {
            const uint32_t p = stack.back();
            stack.pop_back();
            used[p] = stamp;
            if (state[p] != kAbsent) continue;
            state[p] = kAsked, ++pending;
            out.push_back(p);
            for (uint32_t i = (*first)[p]; i < (*first)[p + 1]; ++i) stack.push_back((*on)[i]);
        }
    }
    bool complete(uint32_t p) const {
        for (uint32_t i = (*first)[p]; i < (*first)[p + 1]; ++i)
            if (state[(*on)[i]] != kThere) return false;
        return true;
    }
};

struct Gpu {
    ComPtr<ID3D12Device2> device;
    ComPtr<ID3D12CommandQueue> queue;
    ComPtr<ID3D12Fence> fence;
    ComPtr<ID3D12InfoQueue> info;
    HANDLE event = nullptr;
    uint64_t value = 0, frequency = 1;
    std::string name;

    void open(bool debug) {
        if (debug) {
            ComPtr<ID3D12Debug> layer;
            OK(D3D12GetDebugInterface(IID_PPV_ARGS(&layer)));
            layer->EnableDebugLayer();
        }
        ComPtr<IDXGIFactory6> factory;
        OK(CreateDXGIFactory2(0, IID_PPV_ARGS(&factory)));
        ComPtr<IDXGIAdapter1> adapter;
        OK(factory->EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IID_PPV_ARGS(&adapter)));
        DXGI_ADAPTER_DESC1 desc{};
        adapter->GetDesc1(&desc);
        char text[256]{};
        WideCharToMultiByte(CP_UTF8, 0, desc.Description, -1, text, sizeof text, nullptr, nullptr);
        name = text;
        OK(D3D12CreateDevice(adapter.Get(), D3D_FEATURE_LEVEL_12_1, IID_PPV_ARGS(&device)));
        if (debug) OK(device.As(&info));
        D3D12_FEATURE_DATA_D3D12_OPTIONS7 mesh{};
        device->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS7, &mesh, sizeof mesh);
        if (mesh.MeshShaderTier == D3D12_MESH_SHADER_TIER_NOT_SUPPORTED) std::fprintf(stderr, "no mesh shaders here\n"), std::exit(3);
        D3D12_COMMAND_QUEUE_DESC q{};
        OK(device->CreateCommandQueue(&q, IID_PPV_ARGS(&queue)));
        OK(queue->GetTimestampFrequency(&frequency));
        OK(device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&fence)));
        event = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    }
    ComPtr<ID3D12Resource> buffer(uint64_t bytes, D3D12_HEAP_TYPE type, D3D12_RESOURCE_FLAGS flags = D3D12_RESOURCE_FLAG_NONE) {
        D3D12_HEAP_PROPERTIES heap{};
        heap.Type = type;
        D3D12_RESOURCE_DESC desc{};
        desc.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
        desc.Width = std::max<uint64_t>(bytes, 256), desc.Height = 1, desc.DepthOrArraySize = 1, desc.MipLevels = 1, desc.SampleDesc.Count = 1;
        desc.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR, desc.Flags = flags;
        ComPtr<ID3D12Resource> out;
        const D3D12_RESOURCE_STATES state = type == D3D12_HEAP_TYPE_UPLOAD ? D3D12_RESOURCE_STATE_GENERIC_READ : type == D3D12_HEAP_TYPE_READBACK ? D3D12_RESOURCE_STATE_COPY_DEST : D3D12_RESOURCE_STATE_COMMON;
        OK(device->CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, nullptr, IID_PPV_ARGS(&out)));
        return out;
    }
    void wait(uint64_t until) {
        if (fence->GetCompletedValue() >= until) return;
        OK(fence->SetEventOnCompletion(until, event));
        WaitForSingleObject(event, INFINITE);
    }
    void complain() {
        if (!info) return;
        const UINT64 n = info->GetNumStoredMessages();
        for (UINT64 i = 0; i < std::min<UINT64>(n, 12); ++i) {
            SIZE_T size = 0;
            info->GetMessage(i, nullptr, &size);
            std::vector<uint8_t> bytes(size);
            auto* m = reinterpret_cast<D3D12_MESSAGE*>(bytes.data());
            info->GetMessage(i, m, &size);
            if (m->Severity <= D3D12_MESSAGE_SEVERITY_WARNING) std::fprintf(stderr, "D3D12: %s\n", m->pDescription);
        }
        info->ClearStoredMessages();
    }
};

std::vector<uint8_t> shader(const char* name) {
    std::ifstream file(std::string(CVR_GIANT_SHADERS) + "/" + name + ".dxil", std::ios::binary);
    std::vector<uint8_t> bytes((std::istreambuf_iterator<char>(file)), {});
    if (bytes.empty()) std::fprintf(stderr, "no shader %s\n", name), std::exit(2);
    return bytes;
}

template <D3D12_PIPELINE_STATE_SUBOBJECT_TYPE Type, class T>
struct alignas(void*) Sub {
    D3D12_PIPELINE_STATE_SUBOBJECT_TYPE type = Type;
    T value{};
};

struct Frame {
    ComPtr<ID3D12CommandAllocator> allocator;
    ComPtr<ID3D12Resource> upload, back;
    uint8_t* to = nullptr;
    uint64_t done = 0;
};
struct Measured {
    double cpu = 0, gpu = 0, walk = 0, draw = 0;
    uint32_t counters[kCounterBytes / 4]{};
    uint32_t loads = 0;
    uint64_t pixels = 0;                     // drawn, over one another too
};
constexpr uint64_t kConstantsAt = 0, kCountersAt = 1024, kArgsAt = 1280, kTableAt = 4096, kPagesAt = 65536;
constexpr uint64_t kUpload = kPagesAt + uint64_t(kLoads) * CVR_VGG_PAGE;
constexpr uint64_t kBack = 4096 + uint64_t(kFeedback) * 4;

struct View {
    Gpu gpu;
    CvrVggHeader h{};
    Reader reader;
    Residency residency;
    std::vector<uint32_t> first, on;
    uint32_t width = 2080, height = 2104, copies = 1, how = 3, places = 0;
    float around = 0;                        // of where it is looked at from, about y
    float error_px = 1;
    ComPtr<ID3D12RootSignature> signature;
    ComPtr<ID3D12PipelineState> roots, turn, nodes, groups, clusters, draws, mesh;
    ComPtr<ID3D12CommandSignature> dispatch, dispatch_mesh;
    ComPtr<ID3D12Resource> pool, node_buffer, group_buffer, place_buffer, resident, queue_buffer, wanted, visible, counters, stamps, feedback, args;
    ComPtr<ID3D12Resource> color, depth;
    ComPtr<ID3D12DescriptorHeap> rtv, dsv;
    ComPtr<ID3D12QueryHeap> clock, samples;
    ComPtr<ID3D12GraphicsCommandList6> list;
    Frame frames[kFrames];
    uint32_t stamp = 0;
    // Where the pool cannot hold what is asked for, larger errors are allowed, until it can.
    float pressure = 1;
    uint32_t short_of = 0;                   // the last frame there was no place
    float too_little = 1;                    // what was not enough then

    ComPtr<ID3D12PipelineState> compute(const char* name) {
        const auto code = shader(name);
        D3D12_COMPUTE_PIPELINE_STATE_DESC desc{};
        desc.pRootSignature = signature.Get(), desc.CS = {code.data(), code.size()};
        ComPtr<ID3D12PipelineState> out;
        OK(gpu.device->CreateComputePipelineState(&desc, IID_PPV_ARGS(&out)));
        return out;
    }
    void load(const char* name, uint32_t megabytes) {
        reader.file = CreateFileA(name, GENERIC_READ, FILE_SHARE_READ, nullptr, OPEN_EXISTING, FILE_FLAG_RANDOM_ACCESS, nullptr);
        if (reader.file == INVALID_HANDLE_VALUE || !reader.get(0, &h, sizeof h) || h.magic != CVR_VGG_MAGIC || h.version != CVR_VGG_VERSION) std::fprintf(stderr, "%s cannot be read\n", name), std::exit(2);
        first.resize(size_t(h.page_count) + 1), on.resize(h.dependency_count);
        std::vector<uint8_t> tables(size_t(h.dependency_first_at - h.nodes_at));
        if (!reader.get(h.nodes_at, tables.data(), tables.size()) || !reader.get(h.dependency_first_at, first.data(), first.size() * 4) || (!on.empty() && !reader.get(h.dependencies_at, on.data(), on.size() * 4)))
            std::fprintf(stderr, "%s is cut short\n", name), std::exit(2);
        reader.begins.resize(size_t(h.page_count) + 1);
        if (!reader.get(h.page_at_at, reader.begins.data(), reader.begins.size() * 8)) std::fprintf(stderr, "%s is cut short\n", name), std::exit(2);
        reader.start(4);
        places = std::min<uint32_t>(megabytes * 16, std::max(h.page_count, 16u));
        residency.first = &first, residency.on = &on;
        residency.begin(h.page_count, places);

        constexpr auto kUav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        const uint64_t node_bytes = uint64_t(h.node_count) * sizeof(CvrVggNode), group_bytes = uint64_t(h.group_count) * sizeof(CvrVggGroup);
        pool = gpu.buffer(uint64_t(places) * CVR_VGG_PAGE, D3D12_HEAP_TYPE_DEFAULT);
        node_buffer = gpu.buffer(node_bytes, D3D12_HEAP_TYPE_DEFAULT), group_buffer = gpu.buffer(group_bytes, D3D12_HEAP_TYPE_DEFAULT);
        place_buffer = gpu.buffer(uint64_t(copies) * 16, D3D12_HEAP_TYPE_DEFAULT);
        resident = gpu.buffer(uint64_t(h.page_count) * 4, D3D12_HEAP_TYPE_DEFAULT, kUav), stamps = gpu.buffer(uint64_t(h.page_count) * 4, D3D12_HEAP_TYPE_DEFAULT, kUav);
        queue_buffer = gpu.buffer(uint64_t(kQueue) * 8, D3D12_HEAP_TYPE_DEFAULT, kUav), wanted = gpu.buffer(uint64_t(kGroups) * 8, D3D12_HEAP_TYPE_DEFAULT, kUav);
        visible = gpu.buffer(uint64_t(kVisible) * 8 + 8, D3D12_HEAP_TYPE_DEFAULT, kUav), counters = gpu.buffer(256, D3D12_HEAP_TYPE_DEFAULT, kUav);
        feedback = gpu.buffer(uint64_t(kFeedback) * 4, D3D12_HEAP_TYPE_DEFAULT, kUav), args = gpu.buffer(256, D3D12_HEAP_TYPE_DEFAULT, kUav);

        // what is always there (a committed buffer begins with zeros)
        auto up = gpu.buffer(tables.size() + uint64_t(copies) * 16, D3D12_HEAP_TYPE_UPLOAD);
        uint8_t* to = nullptr;
        OK(up->Map(0, nullptr, reinterpret_cast<void**>(&to)));
        std::memcpy(to, tables.data(), tables.size());
        const uint32_t side = uint32_t(std::ceil(std::sqrt(double(copies))));
        for (uint32_t i = 0; i < copies; ++i) {
            // (a mesh of the game's is as large as it is: here it is as large as the rock)
            const float size = h.mesh[0] ? 1.2f / h.radius : 1;
            const float at[4] = {(float(i % side) - float(side - 1) / 2) * 3 - (h.mesh[0] ? h.center[0] * size : 0), h.mesh[0] ? -h.center[1] * size : 0, -float(i / side) * 3 - (h.mesh[0] ? h.center[2] * size : 0), size};
            std::memcpy(to + tables.size() + size_t(i) * 16, at, 16);
        }
        ComPtr<ID3D12CommandAllocator> allocator;
        OK(gpu.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&allocator)));
        OK(gpu.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, allocator.Get(), nullptr, IID_PPV_ARGS(&list)));
        list->CopyBufferRegion(node_buffer.Get(), 0, up.Get(), 0, node_bytes);
        list->CopyBufferRegion(group_buffer.Get(), 0, up.Get(), h.groups_at - h.nodes_at, group_bytes);
        list->CopyBufferRegion(place_buffer.Get(), 0, up.Get(), tables.size(), uint64_t(copies) * 16);
        OK(list->Close());
        ID3D12CommandList* lists[] = {list.Get()};
        gpu.queue->ExecuteCommandLists(1, lists);
        OK(gpu.queue->Signal(gpu.fence.Get(), ++gpu.value));
        gpu.wait(gpu.value);
    }
    void make() {
        // b0; t0..t5; u0..u6
        D3D12_ROOT_PARAMETER p[14]{};
        for (int i = 0; i < 14; ++i) {
            p[i].ParameterType = i == 0 ? D3D12_ROOT_PARAMETER_TYPE_CBV : i < 7 ? D3D12_ROOT_PARAMETER_TYPE_SRV : D3D12_ROOT_PARAMETER_TYPE_UAV;
            p[i].Descriptor.ShaderRegister = i == 0 ? 0 : i < 7 ? i - 1 : i - 7;
        }
        D3D12_ROOT_SIGNATURE_DESC desc{};
        desc.NumParameters = 14, desc.pParameters = p;
        ComPtr<ID3DBlob> blob, error;
        OK(D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &blob, &error));
        OK(gpu.device->CreateRootSignature(0, blob->GetBufferPointer(), blob->GetBufferSize(), IID_PPV_ARGS(&signature)));
        roots = compute("roots"), turn = compute("turn"), nodes = compute("nodes"), groups = compute("groups"), clusters = compute("clusters"), draws = compute("draws");

        const auto ms = shader("mesh"), ps = shader("color");
        struct {
            Sub<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, ID3D12RootSignature*> root;
            Sub<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, D3D12_SHADER_BYTECODE> ms;
            Sub<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, D3D12_SHADER_BYTECODE> ps;
            Sub<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, D3D12_RASTERIZER_DESC> raster;
            Sub<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, D3D12_DEPTH_STENCIL_DESC> depth;
            Sub<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, D3D12_RT_FORMAT_ARRAY> targets;
            Sub<D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, DXGI_FORMAT> format;
        } s;
        s.root.value = signature.Get();
        s.ms.value = {ms.data(), ms.size()}, s.ps.value = {ps.data(), ps.size()};
        s.raster.value.FillMode = D3D12_FILL_MODE_SOLID, s.raster.value.CullMode = D3D12_CULL_MODE_BACK, s.raster.value.FrontCounterClockwise = TRUE, s.raster.value.DepthClipEnable = TRUE;
        s.depth.value.DepthEnable = TRUE, s.depth.value.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ALL, s.depth.value.DepthFunc = D3D12_COMPARISON_FUNC_GREATER;
        s.targets.value.NumRenderTargets = 1, s.targets.value.RTFormats[0] = kColor;
        s.format.value = DXGI_FORMAT_D32_FLOAT;
        D3D12_PIPELINE_STATE_STREAM_DESC stream{sizeof s, &s};
        OK(gpu.device->CreatePipelineState(&stream, IID_PPV_ARGS(&mesh)));

        for (const bool m : {false, true}) {
            D3D12_INDIRECT_ARGUMENT_DESC argument{};
            argument.Type = m ? D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH : D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH;
            D3D12_COMMAND_SIGNATURE_DESC c{};
            c.ByteStride = 12, c.NumArgumentDescs = 1, c.pArgumentDescs = &argument;
            OK(gpu.device->CreateCommandSignature(&c, nullptr, IID_PPV_ARGS(m ? &dispatch_mesh : &dispatch)));
        }
        const auto texture = [&](DXGI_FORMAT format, D3D12_RESOURCE_FLAGS flags, D3D12_RESOURCE_STATES state, D3D12_CLEAR_VALUE clear) {
            D3D12_HEAP_PROPERTIES heap{};
            heap.Type = D3D12_HEAP_TYPE_DEFAULT;
            D3D12_RESOURCE_DESC d{};
            d.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
            d.Width = width * 2, d.Height = height, d.DepthOrArraySize = 1, d.MipLevels = 1, d.Format = format, d.SampleDesc.Count = 1, d.Flags = flags;
            ComPtr<ID3D12Resource> out;
            clear.Format = format;
            OK(gpu.device->CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &d, state, &clear, IID_PPV_ARGS(&out)));
            return out;
        };
        color = texture(kColor, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_STATE_RENDER_TARGET, {});
        depth = texture(DXGI_FORMAT_D32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_STATE_DEPTH_WRITE, {});
        D3D12_DESCRIPTOR_HEAP_DESC heap{D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 1};
        OK(gpu.device->CreateDescriptorHeap(&heap, IID_PPV_ARGS(&rtv)));
        heap.Type = D3D12_DESCRIPTOR_HEAP_TYPE_DSV;
        OK(gpu.device->CreateDescriptorHeap(&heap, IID_PPV_ARGS(&dsv)));
        gpu.device->CreateRenderTargetView(color.Get(), nullptr, rtv->GetCPUDescriptorHandleForHeapStart());
        gpu.device->CreateDepthStencilView(depth.Get(), nullptr, dsv->GetCPUDescriptorHandleForHeapStart());
        D3D12_QUERY_HEAP_DESC q{D3D12_QUERY_HEAP_TYPE_TIMESTAMP, 4 * kFrames};
        OK(gpu.device->CreateQueryHeap(&q, IID_PPV_ARGS(&clock)));
        q = {D3D12_QUERY_HEAP_TYPE_OCCLUSION, kFrames};
        OK(gpu.device->CreateQueryHeap(&q, IID_PPV_ARGS(&samples)));
        for (Frame& f : frames) {
            OK(gpu.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&f.allocator)));
            f.upload = gpu.buffer(kUpload, D3D12_HEAP_TYPE_UPLOAD), f.back = gpu.buffer(kBack, D3D12_HEAP_TYPE_READBACK);
            OK(f.upload->Map(0, nullptr, reinterpret_cast<void**>(&f.to)));
        }
    }
    void barrier(std::initializer_list<ID3D12Resource*> uav) {
        std::vector<D3D12_RESOURCE_BARRIER> all;
        for (ID3D12Resource* r : uav) {
            D3D12_RESOURCE_BARRIER b{};
            b.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV, b.UAV.pResource = r;
            all.push_back(b);
        }
        list->ResourceBarrier(UINT(all.size()), all.data());
    }
    void change(std::initializer_list<ID3D12Resource*> of, D3D12_RESOURCE_STATES from, D3D12_RESOURCE_STATES to) {
        std::vector<D3D12_RESOURCE_BARRIER> all;
        for (ID3D12Resource* r : of) {
            D3D12_RESOURCE_BARRIER b{};
            b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
            b.Transition = {r, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, from, to};
            all.push_back(b);
        }
        list->ResourceBarrier(UINT(all.size()), all.data());
    }

    // What the frame of this place two frames ago told, and what this one does about it.
    uint32_t pages(Frame& f, Measured& m) {
        std::vector<uint32_t> ask;
        if (f.done) {
            const uint32_t* back = nullptr;
            OK(f.back->Map(0, nullptr, reinterpret_cast<void**>(const_cast<uint32_t**>(&back))));
            const uint64_t* t = reinterpret_cast<const uint64_t*>(back);
            const auto ms = [&](int a, int b) { return double(t[b] - t[a]) * 1000 / double(gpu.frequency); };
            m.gpu = ms(0, 3), m.walk = ms(0, 1), m.draw = ms(1, 2);
            m.pixels = t[4];
            std::memcpy(m.counters, back + 16, kCounterBytes);
            const uint32_t told = std::min(m.counters[5], kFeedback);
            for (uint32_t i = 0; i < told; ++i) {
                const uint32_t page = back[1024 + i] & 0x7FFFFFFF;
                if (back[1024 + i] >> 31) residency.ask(page, stamp, ask);
                else residency.used[page] = stamp;
            }
            f.back->Unmap(0, nullptr);
        }
        if (stamp == 1) residency.ask(h.page_count - 1, stamp, ask);
        residency.used[h.page_count - 1] = ~0u;
        {
            std::lock_guard<std::mutex> hold(reader.lock);
            reader.asked.insert(reader.asked.end(), ask.begin(), ask.end());
            for (auto& r : reader.read) residency.state[r.first] = Residency::kRead, residency.ready.push_back(std::move(r));
            reader.read.clear();
        }
        if (!ask.empty()) reader.some.notify_all();

        // into the pool, what others depend on first; places are taken from who was not used for longest and nobody holds
        uint32_t loads = 0, changes = 0;
        uint32_t* table = reinterpret_cast<uint32_t*>(f.to + kTableAt);
        const auto tell = [&](uint32_t page, uint32_t value) {
            table[changes] = value;
            list->CopyBufferRegion(resident.Get(), uint64_t(page) * 4, f.upload.Get(), kTableAt + uint64_t(changes++) * 4, 4);
        };
        std::vector<uint32_t> old;
        size_t next_old = 0;
        std::sort(residency.ready.begin(), residency.ready.end(), [](const auto& a, const auto& b) { return a.first > b.first; });
        std::vector<std::pair<uint32_t, std::vector<uint8_t>>> later;
        bool begun = false;
        for (auto& r : residency.ready) {
            const uint32_t page = r.first;
            if (loads == kLoads || !residency.complete(page)) {
                later.push_back(std::move(r));
                continue;
            }
            if (!begun) {
                change({pool.Get(), resident.Get()}, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST);
                begun = true;
            }
            if (residency.free.empty()) {
                if (old.empty()) {
                    for (uint32_t p : residency.there)
                        if (residency.used[p] + 8 < stamp && residency.used[p] != ~0u) old.push_back(p);
                    std::sort(old.begin(), old.end(), [&](uint32_t a, uint32_t b) { return residency.used[a] != residency.used[b] ? residency.used[a] < residency.used[b] : a < b; });
                }
                while (next_old < old.size() && residency.free.empty()) {
                    const uint32_t p = old[next_old++];
                    if (residency.state[p] != Residency::kThere || residency.holders[p] || residency.used[p] == stamp) continue;
                    residency.state[p] = Residency::kAbsent;
                    residency.free.push_back(residency.place[p]);
                    for (uint32_t i = first[p]; i < first[p + 1]; ++i) --residency.holders[on[i]];
                    tell(p, 0);
                    ++residency.evicted;
                }
                if (residency.free.empty()) {
                    // no room: whoever needs it asks again
                    residency.state[page] = Residency::kAbsent, --residency.pending, ++residency.starved;
                    short_of = stamp;
                    continue;
                }
            }
            const uint32_t to = residency.free.back();
            residency.free.pop_back();
            std::memcpy(f.to + kPagesAt + uint64_t(loads) * CVR_VGG_PAGE, r.second.data(), CVR_VGG_PAGE);
            list->CopyBufferRegion(pool.Get(), uint64_t(to) * CVR_VGG_PAGE, f.upload.Get(), kPagesAt + uint64_t(loads) * CVR_VGG_PAGE, CVR_VGG_PAGE);
            residency.state[page] = Residency::kThere, residency.place[page] = to, --residency.pending, ++residency.loaded;
            residency.used[page] = std::max(residency.used[page], stamp);
            for (uint32_t i = first[page]; i < first[page + 1]; ++i) ++residency.holders[on[i]];
            residency.there.push_back(page);
            tell(page, to + 1);
            ++loads;
        }
        residency.ready.swap(later);
        if (next_old) residency.there.erase(std::remove_if(residency.there.begin(), residency.there.end(), [&](uint32_t p) { return residency.state[p] != Residency::kThere; }), residency.there.end());
        if (begun) change({pool.Get(), resident.Get()}, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        m.loads = loads;
        if (short_of == stamp) {
            pressure = std::min(pressure * 1.03f, 64.0f), too_little = pressure;
        } else if (pressure > 1 && stamp % 16 == 0 && short_of + 32 < stamp) {
            // (back only while a good part of the pool is of no use to anybody)
            size_t idle = residency.free.size();
            for (uint32_t p : residency.there) idle += residency.used[p] + 8 < stamp && !residency.holders[p];
            const float least = short_of + 900 < stamp ? 1.0f : std::max(too_little * 1.05f, 1.0f);
            if (idle * 5 > places) pressure = std::max(pressure * 0.97f, std::min(least, pressure));
        }
        return loads;
    }

    Measured frame(Constants c) {
        Frame& f = frames[stamp % kFrames];
        gpu.wait(f.done);
        const double begin = now();
        Measured m;
        ++stamp;
        OK(f.allocator->Reset());
        OK(list->Reset(f.allocator.Get(), nullptr));
        const uint32_t which = uint32_t(&f - frames) * 4;
        list->EndQuery(clock.Get(), D3D12_QUERY_TYPE_TIMESTAMP, which);
        constexpr auto kUavState = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        constexpr auto kRead = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        if (stamp == 1) {
            change({pool.Get(), node_buffer.Get(), group_buffer.Get(), place_buffer.Get(), resident.Get()}, D3D12_RESOURCE_STATE_COMMON, kRead);
            change({queue_buffer.Get(), wanted.Get(), visible.Get(), counters.Get(), stamps.Get(), feedback.Get(), args.Get()}, D3D12_RESOURCE_STATE_COMMON, kUavState);
        }
        pages(f, m);
        c.step = h.step, c.stamp = stamp, c.how = how, c.roots = h.root_count, c.instances = copies;
        c.queue_room = kQueue, c.group_room = kGroups, c.visible_room = kVisible, c.feedback_room = kFeedback;
        c.eye[0][3] *= pressure;
        std::memcpy(f.to + kConstantsAt, &c, sizeof c);
        uint32_t start[kCounterBytes / 4] = {0, copies * h.root_count, copies * h.root_count};
        std::memcpy(f.to + kCountersAt, start, sizeof start);
        const uint32_t first_args[3] = {(copies * h.root_count + 63) / 64, 1, 1};
        std::memcpy(f.to + kArgsAt, first_args, 12);
        change({counters.Get(), args.Get()}, kUavState, D3D12_RESOURCE_STATE_COPY_DEST);
        list->CopyBufferRegion(counters.Get(), 0, f.upload.Get(), kCountersAt, kCounterBytes);
        list->CopyBufferRegion(args.Get(), 0, f.upload.Get(), kArgsAt, 12);
        change({counters.Get()}, D3D12_RESOURCE_STATE_COPY_DEST, kUavState);
        change({args.Get()}, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT);

        list->SetComputeRootSignature(signature.Get());
        list->SetGraphicsRootSignature(signature.Get());
        ID3D12Resource* reads[] = {pool.Get(), node_buffer.Get(), group_buffer.Get(), place_buffer.Get(), resident.Get()};
        ID3D12Resource* writes[] = {queue_buffer.Get(), wanted.Get(), visible.Get(), counters.Get(), stamps.Get(), feedback.Get(), args.Get()};
        list->SetComputeRootConstantBufferView(0, f.upload->GetGPUVirtualAddress() + kConstantsAt);
        list->SetGraphicsRootConstantBufferView(0, f.upload->GetGPUVirtualAddress() + kConstantsAt);
        for (int i = 0; i < 5; ++i) list->SetComputeRootShaderResourceView(1 + i, reads[i]->GetGPUVirtualAddress()), list->SetGraphicsRootShaderResourceView(1 + i, reads[i]->GetGPUVirtualAddress());
        for (int i = 0; i < 7; ++i) list->SetComputeRootUnorderedAccessView(7 + i, writes[i]->GetGPUVirtualAddress());
        const auto indirect = [&](ID3D12PipelineState* what) {
            list->SetPipelineState(what);
            list->ExecuteIndirect(dispatch.Get(), 1, args.Get(), 0, nullptr, 0);
        };
        const auto single = [&](ID3D12PipelineState* what) {
            change({args.Get()}, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, kUavState);
            list->SetPipelineState(what);
            list->Dispatch(1, 1, 1);
            change({args.Get()}, kUavState, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT);
        };
        list->SetPipelineState(roots.Get());
        list->Dispatch(first_args[0], 1, 1);
        barrier({queue_buffer.Get()});
        for (uint32_t round = 0; round < kRounds; ++round) {
            if (round) {
                single(turn.Get());
                barrier({counters.Get()});
            }
            indirect(nodes.Get());
            barrier({queue_buffer.Get(), counters.Get()});
        }
        single(groups.Get());
        barrier({wanted.Get(), counters.Get()});
        indirect(clusters.Get());
        barrier({visible.Get(), counters.Get()});
        single(draws.Get());
        change({visible.Get()}, kUavState, kRead);
        list->EndQuery(clock.Get(), D3D12_QUERY_TYPE_TIMESTAMP, which + 1);

        const D3D12_CPU_DESCRIPTOR_HANDLE target = rtv->GetCPUDescriptorHandleForHeapStart(), z = dsv->GetCPUDescriptorHandleForHeapStart();
        const float black[4] = {};
        list->ClearRenderTargetView(target, black, 0, nullptr);
        list->ClearDepthStencilView(z, D3D12_CLEAR_FLAG_DEPTH, 0, 0, 0, nullptr);
        list->OMSetRenderTargets(1, &target, FALSE, &z);
        const float w = float(width);
        const D3D12_VIEWPORT ports[2] = {{0, 0, w, float(height), 0, 1}, {w, 0, w, float(height), 0, 1}};
        const D3D12_RECT sides[2] = {{0, 0, LONG(width), LONG(height)}, {LONG(width), 0, LONG(width * 2), LONG(height)}};
        list->RSSetViewports(2, ports);
        list->RSSetScissorRects(2, sides);
        list->SetGraphicsRootShaderResourceView(6, visible->GetGPUVirtualAddress());
        list->SetPipelineState(mesh.Get());
        list->BeginQuery(samples.Get(), D3D12_QUERY_TYPE_OCCLUSION, which / 4);
        list->ExecuteIndirect(dispatch_mesh.Get(), 1, args.Get(), 0, nullptr, 0);
        list->EndQuery(samples.Get(), D3D12_QUERY_TYPE_OCCLUSION, which / 4);
        list->EndQuery(clock.Get(), D3D12_QUERY_TYPE_TIMESTAMP, which + 2);

        change({visible.Get()}, kRead, kUavState);
        change({args.Get()}, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, kUavState);
        change({counters.Get(), feedback.Get()}, kUavState, D3D12_RESOURCE_STATE_COPY_SOURCE);
        list->CopyBufferRegion(f.back.Get(), 64, counters.Get(), 0, kCounterBytes);
        list->CopyBufferRegion(f.back.Get(), 4096, feedback.Get(), 0, uint64_t(kFeedback) * 4);
        change({counters.Get(), feedback.Get()}, D3D12_RESOURCE_STATE_COPY_SOURCE, kUavState);
        list->EndQuery(clock.Get(), D3D12_QUERY_TYPE_TIMESTAMP, which + 3);
        list->ResolveQueryData(clock.Get(), D3D12_QUERY_TYPE_TIMESTAMP, which, 4, f.back.Get(), 0);
        list->ResolveQueryData(samples.Get(), D3D12_QUERY_TYPE_OCCLUSION, which / 4, 1, f.back.Get(), 32);
        OK(list->Close());
        ID3D12CommandList* lists[] = {list.Get()};
        gpu.queue->ExecuteCommandLists(1, lists);
        OK(gpu.queue->Signal(gpu.fence.Get(), ++gpu.value));
        f.done = gpu.value;
        m.cpu = now() - begin;
        gpu.complain();
        return m;
    }

    void shot(const std::string& name) {
        gpu.wait(gpu.value);
        const uint64_t row = (uint64_t(width) * 2 * 4 + 255) & ~255ull;
        auto back = gpu.buffer(row * height, D3D12_HEAP_TYPE_READBACK);
        Frame& f = frames[stamp % kFrames];
        OK(f.allocator->Reset());
        OK(list->Reset(f.allocator.Get(), nullptr));
        change({color.Get()}, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
        D3D12_TEXTURE_COPY_LOCATION from{color.Get(), D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX}, to{back.Get(), D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT};
        to.PlacedFootprint.Footprint = {kColor, width * 2, height, 1, UINT(row)};
        list->CopyTextureRegion(&to, 0, 0, 0, &from, nullptr);
        change({color.Get()}, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
        OK(list->Close());
        ID3D12CommandList* lists[] = {list.Get()};
        gpu.queue->ExecuteCommandLists(1, lists);
        OK(gpu.queue->Signal(gpu.fence.Get(), ++gpu.value));
        gpu.wait(gpu.value);
        const uint8_t* bytes = nullptr;
        OK(back->Map(0, nullptr, reinterpret_cast<void**>(const_cast<uint8_t**>(&bytes))));
        std::ofstream file(name, std::ios::binary);
        file << "P6\n" << width * 2 << " " << height << "\n255\n";
        std::vector<char> line(size_t(width) * 6);
        for (uint32_t y = 0; y < height; ++y) {
            for (uint32_t x = 0; x < width * 2; ++x)
                for (int k = 0; k < 3; ++k) line[size_t(x) * 3 + k] = char(bytes[y * row + size_t(x) * 4 + k]);
            file.write(line.data(), std::streamsize(line.size()));
        }
    }
};

double middle(std::vector<double> v, double at = 0.5) {
    std::sort(v.begin(), v.end());
    return v.empty() ? 0 : v[std::min(v.size() - 1, size_t(double(v.size()) * at))];
}

}  // namespace

int main(int argc, char** argv) {
    if (argc < 2) return std::fprintf(stderr, "vg_giant_view <file> [--pool <MB>] [--size <w> <h>] [--error <px>] [--copies <n>] [--colours] [--flat] [--turn <degrees>] [--shots <prefix>] [--debug]\n"), 2;
    View v;
    uint32_t megabytes = 1024;
    std::string shots;
    bool debug = false;
    for (int i = 2; i < argc; ++i) {
        const std::string a = argv[i];
        if (a == "--pool" && i + 1 < argc) megabytes = uint32_t(std::atoi(argv[++i]));
        else if (a == "--size" && i + 2 < argc) v.width = uint32_t(std::atoi(argv[++i])), v.height = uint32_t(std::atoi(argv[++i]));
        else if (a == "--error" && i + 1 < argc) v.error_px = float(std::atof(argv[++i]));
        else if (a == "--copies" && i + 1 < argc) v.copies = uint32_t(std::atoi(argv[++i]));
        else if (a == "--colours") v.how |= 4;
        else if (a == "--flat") v.how |= 8;
        else if (a == "--turn" && i + 1 < argc) v.around = float(std::atof(argv[++i]));
        else if (a == "--shots" && i + 1 < argc) shots = argv[++i];
        else if (a == "--debug") debug = true;
        else return std::fprintf(stderr, "what is %s?\n", argv[i]), 2;
    }
    v.gpu.open(debug);
    v.load(argv[1], megabytes);
    v.make();
    std::printf("%s, %u x %u an eye, %.2f px; %.1f M triangles, %u copies: %.1f M; pool %.0f of %.0f MB\n", v.gpu.name.c_str(), v.width, v.height, v.error_px, double(v.h.triangles) / 1e6, v.copies,
                double(v.h.triangles) * v.copies / 1e6, double(v.places) / 16, double(v.h.page_count) / 16);

    const float turn = v.around / 57.29578f;
    const Vec out = unit({0.45f * std::cos(turn) + std::sin(turn), 0.35f, std::cos(turn) - 0.45f * std::sin(turn)});
    const auto camera = [&](float away, float turned) {
        Constants c{};
        const Vec at = out * away, aside = unit(cross(out, {0, 1, 0}));
        // (close by it looks along the surface a little)
        look(c, at, out * (away - 1) + aside * turned, 1.0f, float(v.width) / float(v.height), 0.063f, 0.005f, v.error_px, float(v.height));
        return c;
    };
    const struct { const char* name; float away, turned; } stops[] = {{"far", 3.2f, 0}, {"near", 1.75f, 0.1f}, {"close", 1.3f, 0.5f}};
    std::printf("%-6s%10s%10s%10s%10s%12s%10s%10s%9s%9s%9s%10s%8s%10s\n", "", "cpu ms", "gpu ms", "walk", "draw", "triangles", "clusters", "groups", "nodes", "missing", "pages", "pixels", "error", "settled");
    for (const auto& s : stops) {
        const double begin = now();
        int quiet = 0, frames = 0;
        for (; quiet < 8 && now() - begin < 10000; ++frames) {
            const Measured m = v.frame(camera(s.away, s.turned));
            quiet = frames > 4 && !m.counters[9] && !v.residency.pending ? quiet + 1 : 0;
        }
        const double settled = now() - begin;
        std::vector<double> cpu, gpu, walk, draw;
        Measured last;
        for (int i = 0; i < 200; ++i) {
            last = v.frame(camera(s.away, s.turned));
            cpu.push_back(last.cpu), gpu.push_back(last.gpu), walk.push_back(last.walk), draw.push_back(last.draw);
        }
        const uint32_t* n = last.counters;
        std::printf("%-6s%10.3f%10.2f%10.2f%10.2f%12u%10u%10u%9u%9u%9zu%9.2fM%7.2fx%8.0f ms%s\n", s.name, middle(cpu), middle(gpu), middle(walk), middle(draw), n[8], n[4], n[3], n[6], n[9], v.residency.there.size(), double(last.pixels) / 1e6, v.pressure, settled,
                    !last.pixels ? "  NOTHING IS DRAWN" : n[10] ? "  ROOM RAN OUT" : quiet < 8 ? "  NOT SETTLED" : "");
        std::fflush(stdout);
        if (!shots.empty()) v.shot(shots + "_" + s.name + ".ppm");
    }
    // the way back and forth, at 90 frames a second as far as the camera is concerned
    std::vector<double> cpu, gpu;
    uint64_t missing = 0, with = 0;
    const uint64_t loaded = v.residency.loaded;
    for (int i = 0; i < 360; ++i) {
        const float t = 0.5f - 0.5f * std::cos(float(i) / 360 * 6.2831853f);
        const double begin = now();
        const Measured m = v.frame(camera(3.2f * std::pow(1.3f / 3.2f, t), 0.5f * t + 0.6f * std::sin(float(i) / 45)));
        cpu.push_back(m.cpu), gpu.push_back(m.gpu);
        missing += m.counters[9], with += m.counters[9] != 0;
        while (now() - begin < 1000.0 / 90) std::this_thread::yield();
    }
    std::printf("flight: cpu %.3f ms (p99 %.3f), gpu %.2f ms (p99 %.2f), %llu pages read, %llu evicted, %llu found no room; %llu of 360 frames missed something, %.1f groups a frame\n", middle(cpu), middle(cpu, 0.99),
                middle(gpu), middle(gpu, 0.99), (unsigned long long)(v.residency.loaded - loaded), (unsigned long long)v.residency.evicted, (unsigned long long)v.residency.starved, (unsigned long long)with,
                double(missing) / 360);
    if (v.residency.loaded) std::printf("read: %.1f MB, %.1f KB and %.0f us of a reading thread a page\n", double(v.reader.bytes_read) / 1048576, double(v.reader.bytes_read) / 1024 / double(v.residency.loaded + v.residency.starved), double(v.reader.unpacking) / double(v.residency.loaded + v.residency.starved));
    v.gpu.wait(v.gpu.value);
    v.reader.stop();
    return 0;
}
