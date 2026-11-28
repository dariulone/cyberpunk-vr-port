// image_quality.exe: two captures of the same still scene (gpu_features.py keeps one frame of each variant: capture.json
// + f0_e<eye>_color.raw), compared eye by eye -- what a GPU saver costs in the picture and where.
//
//   image_quality A_DIR B_DIR OUT_DIR [--region W,H,OX,OY] [--band PERCENT]
//
// A is the reference (the savers off), B the variant. Per eye, on the luma of the display-encoded colour:
//   * PSNR (dB) and the sharpness ratio (B's Laplacian energy over A's: < 1 blurrier, > 1 sharper) over the whole image
//     and a 6x6 grid;
//   * with --region (the foveated centre as the port's settings give it: width and height in percent of the eye image,
//     offsets in percent, +y down): the same in the centre (the region shrunk by the band), the band round its boundary
//     (where a seam shows) and the periphery (outside the region grown by the band).
// Writes OUT_DIR/quality.json (also to stdout), diff_<eye>.png (|A - B| x 8), B_<eye>.jpg, and 1:1 crops of A | B at
// the region's left and top edges (crop_<eye>_left.png, crop_<eye>_top.png) -- or at the image's left third without
// a region.
#define NOMINMAX
#include <windows.h>
#include <wincodec.h>
#include <wrl/client.h>
#include <algorithm>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <limits>
#include <sstream>
#include <string>
#include <vector>

#pragma comment(lib, "windowscodecs.lib")
#pragma comment(lib, "ole32.lib")
#pragma comment(lib, "oleaut32.lib")

using Microsoft::WRL::ComPtr;

struct Rgb {
    int w{}, h{};
    std::vector<uint8_t> px;   // RGB8, display encoded
};
static bool ReadFile(const std::wstring& path, std::vector<uint8_t>& out) {
    std::ifstream f(path, std::ios::binary);
    if (!f) return false;
    out.assign(std::istreambuf_iterator<char>(f), {});
    return true;
}
static float Half(uint16_t h) {
    const uint32_t s = (h >> 15) & 1, e = (h >> 10) & 31, m = h & 1023;
    float v;
    if (e == 0) v = std::ldexp(float(m), -24);
    else if (e == 31) v = m ? std::numeric_limits<float>::quiet_NaN() : std::numeric_limits<float>::infinity();
    else v = std::ldexp(float(m | 1024), int(e) - 25);
    return s ? -v : v;
}
static float Small(uint32_t bits, int mantissa) {
    const uint32_t e = bits >> mantissa, m = bits & ((1u << mantissa) - 1);
    if (e == 0) return std::ldexp(float(m), -14 - mantissa);
    if (e == 31) return 65504.0f;
    return std::ldexp(float(m | (1u << mantissa)), int(e) - 15 - mantissa);
}
static uint8_t Encode(float linear) {
    linear = std::clamp(std::isfinite(linear) ? linear : 0.f, 0.f, 1.f);
    const float s = linear <= 0.0031308f ? linear * 12.92f : 1.055f * std::pow(linear, 1 / 2.4f) - 0.055f;
    return uint8_t(std::lround(s * 255));
}
// The eye snapshot's DXGI format (stereo_check.cpp's set): 8-bit UNORM / sRGB bytes as stored, float formats encoded.
static bool ToRgb(const std::vector<uint8_t>& raw, int w, int h, int format, Rgb& out) {
    out.w = w; out.h = h; out.px.resize(size_t(w) * h * 3);
    const size_t n = size_t(w) * h;
    auto px = out.px.data();
    switch (format) {
    case 27: case 28: case 29:
        if (raw.size() < n * 4) return false;
        for (size_t i = 0; i < n; ++i) { px[3 * i] = raw[4 * i]; px[3 * i + 1] = raw[4 * i + 1]; px[3 * i + 2] = raw[4 * i + 2]; }
        return true;
    case 87: case 88: case 90: case 91:
        if (raw.size() < n * 4) return false;
        for (size_t i = 0; i < n; ++i) { px[3 * i] = raw[4 * i + 2]; px[3 * i + 1] = raw[4 * i + 1]; px[3 * i + 2] = raw[4 * i]; }
        return true;
    case 23: case 24: case 25: {
        if (raw.size() < n * 4) return false;
        const auto* v = reinterpret_cast<const uint32_t*>(raw.data());
        for (size_t i = 0; i < n; ++i) for (int c = 0; c < 3; ++c) px[3 * i + c] = uint8_t(((v[i] >> (10 * c)) & 1023) * 255 / 1023);
        return true;
    }
    case 10: case 11: {
        if (raw.size() < n * 8) return false;
        const auto* v = reinterpret_cast<const uint16_t*>(raw.data());
        for (size_t i = 0; i < n; ++i) for (int c = 0; c < 3; ++c) px[3 * i + c] = Encode(Half(v[4 * i + c]));
        return true;
    }
    case 26: {
        if (raw.size() < n * 4) return false;
        const auto* v = reinterpret_cast<const uint32_t*>(raw.data());
        for (size_t i = 0; i < n; ++i) {
            px[3 * i] = Encode(Small(v[i] & 2047, 6));
            px[3 * i + 1] = Encode(Small((v[i] >> 11) & 2047, 6));
            px[3 * i + 2] = Encode(Small(v[i] >> 22, 5));
        }
        return true;
    }
    default:
        return false;
    }
}
static bool Save(const std::wstring& path, const Rgb& image, bool jpeg, float quality = 0.92f) {
    ComPtr<IWICImagingFactory> factory;
    if (FAILED(CoCreateInstance(CLSID_WICImagingFactory, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&factory)))) return false;
    ComPtr<IWICStream> stream;
    if (FAILED(factory->CreateStream(&stream)) || FAILED(stream->InitializeFromFilename(path.c_str(), GENERIC_WRITE))) return false;
    ComPtr<IWICBitmapEncoder> encoder;
    if (FAILED(factory->CreateEncoder(jpeg ? GUID_ContainerFormatJpeg : GUID_ContainerFormatPng, nullptr, &encoder)) ||
        FAILED(encoder->Initialize(stream.Get(), WICBitmapEncoderNoCache))) return false;
    ComPtr<IWICBitmapFrameEncode> frame;
    ComPtr<IPropertyBag2> options;
    if (FAILED(encoder->CreateNewFrame(&frame, &options))) return false;
    if (jpeg && options) {
        PROPBAG2 option{}; option.pstrName = const_cast<LPOLESTR>(L"ImageQuality");
        VARIANT value; VariantInit(&value); value.vt = VT_R4; value.fltVal = quality;
        options->Write(1, &option, &value);
    }
    if (FAILED(frame->Initialize(options.Get())) || FAILED(frame->SetSize(image.w, image.h))) return false;
    WICPixelFormatGUID format = GUID_WICPixelFormat24bppBGR;
    if (FAILED(frame->SetPixelFormat(&format))) return false;
    std::vector<uint8_t> bgr(image.px.size());
    for (size_t i = 0; i + 2 < image.px.size(); i += 3) { bgr[i] = image.px[i + 2]; bgr[i + 1] = image.px[i + 1]; bgr[i + 2] = image.px[i]; }
    if (FAILED(frame->WritePixels(image.h, image.w * 3, UINT(bgr.size()), bgr.data()))) return false;
    return SUCCEEDED(frame->Commit()) && SUCCEEDED(encoder->Commit());
}
static Rgb Scale(const Rgb& in, int width) {
    if (width >= in.w) return in;
    Rgb out; out.w = width; out.h = std::max(1, int(std::lround(double(in.h) * width / in.w)));
    out.px.resize(size_t(out.w) * out.h * 3);
    const double sx = double(in.w) / out.w, sy = double(in.h) / out.h;
    for (int y = 0; y < out.h; ++y) for (int x = 0; x < out.w; ++x) {
        const int x0 = int(x * sx), x1 = std::max(x0 + 1, int((x + 1) * sx)), y0 = int(y * sy), y1 = std::max(y0 + 1, int((y + 1) * sy));
        double acc[3]{}; int count = 0;
        for (int yy = y0; yy < y1 && yy < in.h; ++yy) for (int xx = x0; xx < x1 && xx < in.w; ++xx, ++count)
            for (int c = 0; c < 3; ++c) acc[c] += in.px[(size_t(yy) * in.w + xx) * 3 + c];
        for (int c = 0; c < 3; ++c) out.px[(size_t(y) * out.w + x) * 3 + c] = uint8_t(acc[c] / std::max(count, 1) + .5);
    }
    return out;
}
// capture.json of gpu_features.py: the first "color": [w, h, format] per eye, in order.
static bool ColorShapes(const std::wstring& dir, int shapes[2][3]) {
    std::vector<uint8_t> text;
    if (!ReadFile(dir + L"\\capture.json", text)) return false;
    std::string s(text.begin(), text.end());
    size_t at = 0;
    for (int e = 0; e < 2; ++e) {
        at = s.find("\"color\"", at);
        if (at == std::string::npos) return false;
        at = s.find('[', at);
        if (at == std::string::npos) return false;
        if (std::sscanf(s.c_str() + at, "[%d ,%d ,%d", &shapes[e][0], &shapes[e][1], &shapes[e][2]) != 3) return false;
        ++at;
    }
    return true;
}
static bool LoadEye(const std::wstring& dir, int eye, Rgb& out) {
    int shapes[2][3]{};
    if (!ColorShapes(dir, shapes)) return false;
    std::vector<uint8_t> raw;
    wchar_t name[64];
    swprintf_s(name, L"\\f0_e%d_color.raw", eye);
    return ReadFile(dir + name, raw) && ToRgb(raw, shapes[eye][0], shapes[eye][1], shapes[eye][2], out);
}

struct Accum {
    double sq{}, lapA{}, lapB{};
    size_t n{};
    void add(double d, double la, double lb) { sq += d * d; lapA += la * la; lapB += lb * lb; ++n; }
    double psnr() const { return n && sq > 0 ? 10 * std::log10(255.0 * 255.0 / (sq / n)) : (n ? 99.0 : 0.0); }
    double sharp() const { return lapA > 0 ? lapB / lapA : 0.0; }
};
static void Put(std::ostringstream& o, const char* name, const Accum& a) {
    char buf[160];
    std::snprintf(buf, sizeof buf, "\"%s\":{\"psnr\":%.2f,\"sharp\":%.3f,\"pixels\":%zu}", name, a.psnr(), a.sharp(), a.n);
    o << buf;
}

int wmain(int argc, wchar_t** argv) {
    if (argc < 4) {
        std::fprintf(stderr, "usage: image_quality A_DIR B_DIR OUT_DIR [--region W,H,OX,OY] [--band PERCENT]\n");
        return 2;
    }
    const std::wstring a = argv[1], b = argv[2], out = argv[3];
    bool region = false;
    double rw = 0, rh = 0, ox = 0, oy = 0, band = 3.0;
    for (int i = 4; i + 1 < argc; i += 2) {
        const std::wstring key = argv[i];
        if (key == L"--region") region = swscanf_s(argv[i + 1], L"%lf,%lf,%lf,%lf", &rw, &rh, &ox, &oy) == 4;
        else if (key == L"--band") band = _wtof(argv[i + 1]);
    }
    { std::error_code ec; std::filesystem::create_directories(out, ec); }
    if (FAILED(CoInitializeEx(nullptr, COINIT_MULTITHREADED))) return 1;
    std::ostringstream json;
    json << "{";
    const char* names[2] = {"L", "R"};
    Accum total[2], centre[2], ring[2], outer[2];
    bool ok = true;
    for (int e = 0; e < 2 && ok; ++e) {
        Rgb x, y;
        if (!LoadEye(a, e, x) || !LoadEye(b, e, y)) { std::fprintf(stderr, "eye %d: unreadable capture\n", e); ok = false; break; }
        if (x.w != y.w || x.h != y.h) { std::fprintf(stderr, "eye %d: sizes differ\n", e); ok = false; break; }
        const int w = x.w, h = x.h;
        std::vector<float> la(size_t(w) * h), lb(la.size());
        for (size_t i = 0; i < la.size(); ++i) {
            la[i] = 0.2126f * x.px[3 * i] + 0.7152f * x.px[3 * i + 1] + 0.0722f * x.px[3 * i + 2];
            lb[i] = 0.2126f * y.px[3 * i] + 0.7152f * y.px[3 * i + 1] + 0.0722f * y.px[3 * i + 2];
        }
        // the region in pixels, as the port places it (offsets from the image centre, +y down)
        const double left = w * (0.5 + (ox - rw * 0.5) / 100), right = left + w * rw / 100;
        const double top = h * (0.5 + (oy - rh * 0.5) / 100), bottom = top + h * rh / 100;
        const double bx = w * band / 100, by = h * band / 100;
        const int G = 6;
        std::vector<Accum> grid(G * G);
        Rgb heat; heat.w = w; heat.h = h; heat.px.assign(x.px.size(), 0);
        for (int yy = 1; yy + 1 < h; ++yy) for (int xx = 1; xx + 1 < w; ++xx) {
            const size_t i = size_t(yy) * w + xx;
            const double d = double(la[i]) - lb[i];
            const double lapA = 4.0 * la[i] - la[i - 1] - la[i + 1] - la[i - w] - la[i + w];
            const double lapB = 4.0 * lb[i] - lb[i - 1] - lb[i + 1] - lb[i - w] - lb[i + w];
            total[e].add(d, lapA, lapB);
            grid[size_t(std::min(G - 1, yy * G / h)) * G + std::min(G - 1, xx * G / w)].add(d, lapA, lapB);
            if (region) {
                const bool inner = xx >= left + bx && xx < right - bx && yy >= top + by && yy < bottom - by;
                const bool outside = xx < left - bx || xx >= right + bx || yy < top - by || yy >= bottom + by;
                (inner ? centre[e] : outside ? outer[e] : ring[e]).add(d, lapA, lapB);
            }
            const uint8_t g = uint8_t(std::min(255.0, std::fabs(d) * 8));
            heat.px[3 * i] = heat.px[3 * i + 1] = heat.px[3 * i + 2] = g;
        }
        if (region) {   // the region's outline in red on the heat map
            for (int yy = 0; yy < h; ++yy) for (int xx = 0; xx < w; ++xx) {
                const bool edgeX = (std::abs(xx - int(left)) < 2 || std::abs(xx - int(right)) < 2) && yy >= top && yy < bottom;
                const bool edgeY = (std::abs(yy - int(top)) < 2 || std::abs(yy - int(bottom)) < 2) && xx >= left && xx < right;
                if (edgeX || edgeY) { const size_t i = size_t(yy) * w + xx; heat.px[3 * i] = 255; heat.px[3 * i + 1] = heat.px[3 * i + 2] = 0; }
            }
        }
        const std::wstring eye = e ? L"R" : L"L";
        ok = Save(out + L"\\diff_" + eye + L".png", Scale(heat, 1024), false) && Save(out + L"\\B_" + eye + L".jpg", Scale(y, 1400), true);
        // 1:1 crops of A | B across the region's left and top edges (or the image's left third)
        auto crop = [&](int cx, int cy, const std::wstring& tag) {
            const int s = std::min({384, w / 2, h / 2});
            const int x0 = std::clamp(cx - s / 2, 0, w - s), y0 = std::clamp(cy - s / 2, 0, h - s);
            Rgb c; c.w = 2 * s + 4; c.h = s; c.px.assign(size_t(c.w) * c.h * 3, 255);
            for (int yy = 0; yy < s; ++yy) for (int xx = 0; xx < s; ++xx) for (int k = 0; k < 3; ++k) {
                const size_t src = (size_t(y0 + yy) * w + x0 + xx) * 3 + k;
                c.px[(size_t(yy) * c.w + xx) * 3 + k] = x.px[src];
                c.px[(size_t(yy) * c.w + s + 4 + xx) * 3 + k] = y.px[src];
            }
            return Save(out + L"\\crop_" + eye + L"_" + tag + L".png", c, false);
        };
        if (region) ok = ok && crop(int(left), int((top + bottom) / 2), L"left") && crop(int((left + right) / 2), int(top), L"top");
        else ok = ok && crop(w / 3, h / 2, L"left") && crop(w / 2, h / 4, L"top");
        if (!ok) { std::fprintf(stderr, "eye %d: cannot write the images\n", e); break; }
        json << (e ? "," : "") << "\"" << names[e] << "\":{";
        Put(json, "all", total[e]);
        if (region) { json << ","; Put(json, "centre", centre[e]); json << ","; Put(json, "band", ring[e]); json << ","; Put(json, "periphery", outer[e]); }
        json << ",\"grid\":[";
        for (int g = 0; g < G * G; ++g) {
            char buf[64];
            std::snprintf(buf, sizeof buf, "%s[%.2f,%.3f]", g ? "," : "", grid[g].psnr(), grid[g].sharp());
            json << buf;
        }
        json << "]}";
    }
    if (ok) {
        Accum all, c, r, p;
        for (int e = 0; e < 2; ++e) {
            auto merge = [](Accum& into, const Accum& from) { into.sq += from.sq; into.lapA += from.lapA; into.lapB += from.lapB; into.n += from.n; };
            merge(all, total[e]); merge(c, centre[e]); merge(r, ring[e]); merge(p, outer[e]);
        }
        json << ",\"summary\":{";
        Put(json, "all", all);
        if (region) { json << ","; Put(json, "centre", c); json << ","; Put(json, "band", r); json << ","; Put(json, "periphery", p); }
        json << "}";
    }
    json << "}\n";
    CoUninitialize();
    if (!ok) return 1;
    std::ofstream(out + L"\\quality.json") << json.str();
    std::printf("%s", json.str().c_str());
    return 0;
}
