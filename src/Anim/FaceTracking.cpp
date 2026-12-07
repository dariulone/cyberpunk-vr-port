#include <winsock2.h>
#include <ws2tcpip.h>
#include "Anim/FaceTracking.hpp"
#include "Core/Paths.hpp"
#include <algorithm>
#include <atomic>
#include <cstdio>
#include <mutex>
#include <string>
#pragma comment(lib,"ws2_32.lib")

// Versioned, read-only diagnostics: counters and freshness, never face recordings.
// [0] sequence, [1] version, [2] enabled/listening/hooks/bound flags, [3] port,
// [4] socket error, [5] fresh channels, [6] mapped controls, [7] packets,
// [8] malformed, [9] owner passes, [10] facial passes, [11] writes,
// [12] faults, [13] rejected layouts, [14] sample tick, [15] save error.
extern "C" { __declspec(dllexport) std::atomic<uint64_t> CyberpunkVR_FaceTracking[16]{}; }

namespace cvr::face {
namespace {
std::mutex mutex;
Settings settings;
Input input;
Status status;
bool loaded{},networkStarted{};
SOCKET socketHandle=INVALID_SOCKET;
int activePort{};
uint64_t retryAt{};
uint64_t idleUntil{}; // disabled and already cleaned up and published: skip ticks until then
// settings.enabled, readable without the mutex; and a disabled pass has cleaned up and published since the last change.
std::atomic<bool> g_enabled{false};
std::atomic<bool> g_idlePublished{false};
std::string Path(){return paths::FileA(paths::Folder::Config,"face_tracking.ini");}
void Load() {
    if(loaded)return;
    loaded=true;
    FILE* file=nullptr;
    if(fopen_s(&file,Path().c_str(),"r") || !file)return;
    char key[48],line[128];int value;
    while(fgets(line,sizeof(line),file))if(sscanf_s(line,"%47[^=]=%d",key,unsigned(sizeof(key)),&value)==2) {
        const std::string name=key;
        if(name=="enabled")settings.enabled=value==1;
        else if(name=="mouth")settings.mouth=value==1;
        else if(name=="blink")settings.blink=value==1;
        else if(name=="eyes")settings.eyes=value==1;
        else if(name=="brows")settings.brows=value==1;
        else if(name=="port" && value>=1024 && value<=65535)settings.port=value;
    }
    fclose(file);
    g_enabled.store(settings.enabled,std::memory_order_relaxed);
}
void Close() {
    if(socketHandle!=INVALID_SOCKET){closesocket(socketHandle);socketHandle=INVALID_SOCKET;}
    if(networkStarted){WSACleanup();networkStarted=false;}
    status.listening=false;input={};activePort=0;
}
void Publish() {
    const auto config=GetSettings();const auto s=GetStatus();
    const uint64_t flags=(config.enabled?1ull:0ull)|(s.listening?2ull:0ull)|(s.hooks?4ull:0ull)|(s.bound?8ull:0ull);
    const uint64_t values[]{1,flags,uint64_t(config.port),uint64_t(s.socketError),s.fresh,s.mapped,
        s.packets,s.malformed,s.ownerPasses,s.facialPasses,s.writes,s.faults,s.rejected,GetTickCount64(),uint64_t(s.saveError)};
    CyberpunkVR_FaceTracking[0].fetch_add(1);
    for(unsigned i=0;i<std::size(values);++i)CyberpunkVR_FaceTracking[i+1].store(values[i],std::memory_order_relaxed);
    CyberpunkVR_FaceTracking[0].fetch_add(1);
}
}
Settings GetSettings(){std::lock_guard lock(mutex);Load();return settings;}
void SetSettings(Settings value) {
    value.port=std::clamp(value.port,1024,65535);
    std::lock_guard lock(mutex);Load();settings=value;retryAt=0;status.saveError=0;
    g_enabled.store(value.enabled,std::memory_order_relaxed);g_idlePublished.store(false,std::memory_order_relaxed);
    FILE* file=nullptr;
    const auto error=fopen_s(&file,Path().c_str(),"w");
    if(!error && file) {
        const auto written=std::fprintf(file,"; Quest Pro / Steam Link facial tracking in interactive mirrors.\n"
            "enabled=%d\nport=%d\nmouth=%d\nblink=%d\neyes=%d\nbrows=%d\n",
            int(value.enabled),value.port,int(value.mouth),int(value.blink),int(value.eyes),int(value.brows));
        const auto closed=fclose(file);
        if(written<0 || closed)status.saveError=EIO;
    } else status.saveError=error?error:EIO;
}
Input GetInput(){std::lock_guard lock(mutex);return settings.enabled?input:Input{};}
Status GetStatus() {
    auto result=RigStatus();
    std::lock_guard lock(mutex);
    result.listening=status.listening;result.socketError=status.socketError;result.saveError=status.saveError;
    result.packets=status.packets;result.malformed=status.malformed;
    const auto now=GetTickCount64();
    for(unsigned i=0;i<ChannelCount;++i)if(input.Fresh(Channel(i),now))++result.fresh;
    return result;
}
void Tick() {
    // Disabled and already cleaned up and published: nothing changes until the settings do.
    if(!g_enabled.load(std::memory_order_relaxed) && g_idlePublished.load(std::memory_order_relaxed))return;
    if(idleUntil && GetTickCount64()<idleUntil && !GetSettings().enabled)return;
    // Publish after the socket mutex is released, including early exits.
    struct Report { ~Report(){Publish();} } report;
    const auto config=GetSettings();
    if(config.enabled)InstallHooks();
    else ClearMirror();
    std::lock_guard lock(mutex);
    const auto now=GetTickCount64();
    if(!settings.enabled || (activePort && activePort!=settings.port))Close();
    if(!settings.enabled){status.socketError=0;idleUntil=now+250;g_idlePublished.store(true,std::memory_order_relaxed);return;}
    idleUntil=0;
    if(socketHandle==INVALID_SOCKET && now>=retryAt) {
        retryAt=now+2000;
        WSADATA data{};
        const int startup=WSAStartup(MAKEWORD(2,2),&data);
        if(startup){status.socketError=startup;return;}
        networkStarted=true;
        socketHandle=socket(AF_INET,SOCK_DGRAM,IPPROTO_UDP);
        int exclusive=1;
        sockaddr_in address{};address.sin_family=AF_INET;
        address.sin_addr.s_addr=htonl(INADDR_LOOPBACK);address.sin_port=htons(u_short(settings.port));
        u_long nonblocking=1;
        if(socketHandle==INVALID_SOCKET ||
           setsockopt(socketHandle,SOL_SOCKET,SO_EXCLUSIVEADDRUSE,reinterpret_cast<const char*>(&exclusive),sizeof(exclusive))==SOCKET_ERROR ||
           bind(socketHandle,reinterpret_cast<const sockaddr*>(&address),sizeof(address))==SOCKET_ERROR ||
           ioctlsocket(socketHandle,FIONBIO,&nonblocking)==SOCKET_ERROR) {
            const auto error=WSAGetLastError();Close();status.socketError=error;return;
        }
        activePort=settings.port;status.socketError=0;status.listening=true;
    }
    if(socketHandle==INVALID_SOCKET)return;
    std::array<uint8_t,65536> bytes;
    // Bound work even if another local process floods this socket.
    for(unsigned i=0;i<128;++i) {
        const int count=recv(socketHandle,reinterpret_cast<char*>(bytes.data()),int(bytes.size()),0);
        if(count==SOCKET_ERROR) {
            const auto error=WSAGetLastError();
            if(error!=WSAEWOULDBLOCK){Close();status.socketError=error;retryAt=now+2000;}
            break;
        }
        ++status.packets;
        if(!Receive(std::span(bytes.data(),size_t(count)),input,now))++status.malformed;
    }
}
void Shutdown() {
    ClearMirror();
    std::lock_guard lock(mutex);settings.enabled=false;Close();
    g_enabled.store(false,std::memory_order_relaxed);
}
}

// ---- C ABI bridge for Rust build (plugin.rs, mechanics.rs, overlay_panels.rs, pose_hook.rs)
extern "C" {
struct CvrFaceSettings {
    uint8_t enabled, mouth, blink, eyes, brows;
    int32_t port;
};
struct CvrFaceStatus {
    uint8_t listening, hooks, bound, _pad;
    int32_t socket_error, save_error;
    uint32_t fresh, mapped;
    uint64_t packets, malformed, owner_passes, facial_passes, writes, faults, rejected;
};
bool cvr_cpp_face_install_hooks() { return cvr::face::InstallHooks(); }
void cvr_cpp_face_tick() { cvr::face::Tick(); }
void cvr_cpp_face_shutdown() { cvr::face::Shutdown(); }
bool cvr_cpp_face_preserve_mirror_bone(uint32_t index) { return cvr::face::PreserveMirrorBone(index); }
void cvr_cpp_face_bind_mirror(void* entity) { cvr::face::BindMirror(static_cast<RED4ext::ent::Entity*>(entity)); }
void cvr_cpp_face_clear_mirror() { cvr::face::ClearMirror(); }
void cvr_cpp_face_get_settings(CvrFaceSettings* out) {
    if (!out) return;
    const auto s = cvr::face::GetSettings();
    out->enabled = s.enabled ? 1 : 0;
    out->mouth = s.mouth ? 1 : 0;
    out->blink = s.blink ? 1 : 0;
    out->eyes = s.eyes ? 1 : 0;
    out->brows = s.brows ? 1 : 0;
    out->port = s.port;
}
void cvr_cpp_face_set_settings(const CvrFaceSettings* in) {
    if (!in) return;
    cvr::face::Settings s{};
    s.enabled = in->enabled != 0;
    s.mouth = in->mouth != 0;
    s.blink = in->blink != 0;
    s.eyes = in->eyes != 0;
    s.brows = in->brows != 0;
    s.port = in->port;
    cvr::face::SetSettings(s);
}
void cvr_cpp_face_get_status(CvrFaceStatus* out) {
    if (!out) return;
    const auto st = cvr::face::GetStatus();
    out->listening = st.listening ? 1 : 0;
    out->hooks = st.hooks ? 1 : 0;
    out->bound = st.bound ? 1 : 0;
    out->_pad = 0;
    out->socket_error = st.socketError;
    out->save_error = st.saveError;
    out->fresh = st.fresh;
    out->mapped = st.mapped;
    out->packets = st.packets;
    out->malformed = st.malformed;
    out->owner_passes = st.ownerPasses;
    out->facial_passes = st.facialPasses;
    out->writes = st.writes;
    out->faults = st.faults;
    out->rejected = st.rejected;
}
}
