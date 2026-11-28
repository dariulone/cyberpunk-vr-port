// etw_hitch.exe: the per-frame account of a wpr trace (CPU + DiskIO + FileIO profiles) for hitch_etw.py -- one pass in
// time order over the trace's kernel events (OpenTrace / ProcessTrace, raw timestamps: QPC ticks, the clock of the
// frame profiler's Present times), so a multi-gigabyte trace takes seconds, not the minutes a text dump does.
//
//   etw_hitch.exe trace.etl frames.txt out.json --pid N [--thread GameThread]
//
// frames.txt: one frame per line, "start end hitch" (raw clock ticks; hitch 1 for a frame that froze).
// For every frame (from the context switches, exact):
//   cpu    the CPU time of each thread of the game, other  of each other process, busy  of all of them
//   gtWait the watched thread's (GameThread) waits in it by (wait reason, the thread that readied it)
//   disk   the game's disk reads / bytes and everybody's; faults the game's hard faults; files bytes read per file
// and, with their stacks (StackWalk events, raw addresses):
//   waits    the watched thread's waits of 0.5 ms and more; every other game thread's waits of 1 ms and more that
//            touch a hitch frame -- with the stack it waited on (its stack when switched in) and the stack of the
//            thread that readied it (the thread running on that CPU when ReadyThread came)
//   samples  CPU samples of the watched thread, of every game thread in hitch frames, every 8th one elsewhere
// Kernel event layouts: the documented x64 MOF classes (Thread_V3 CSwitch / ReadyThread / TypeGroup1, PerfInfo
// SampledProfile, StackWalk_Event, Process_V4, Image_Load, DiskIo_V3, PageFault_HardFault, FileIo_V3).
#define NOMINMAX
#include <windows.h>
#include <evntrace.h>
#include <evntcons.h>
#include <algorithm>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <cwchar>
#include <string>
#include <unordered_map>
#include <vector>

#pragma comment(lib, "advapi32.lib")

static const GUID THREAD = {0x3d6fa8d1, 0xfe05, 0x11d0, {0x9d, 0xda, 0x00, 0xc0, 0x4f, 0xd7, 0xba, 0x7c}};
static const GUID PROCESS = {0x3d6fa8d0, 0xfe05, 0x11d0, {0x9d, 0xda, 0x00, 0xc0, 0x4f, 0xd7, 0xba, 0x7c}};
static const GUID IMAGE = {0x2cb15d1d, 0x5fc1, 0x11d2, {0xab, 0xe1, 0x00, 0xa0, 0xc9, 0x11, 0xf5, 0x18}};
static const GUID PERFINFO = {0xce1dbfb4, 0x137e, 0x4da6, {0x87, 0xb0, 0x3f, 0x59, 0xaa, 0x10, 0x2c, 0xbc}};
static const GUID STACKWALK = {0xdef2fe46, 0x7bd6, 0x4b80, {0xbd, 0x94, 0xf5, 0x7f, 0xe2, 0x0d, 0x0c, 0xe3}};
static const GUID DISKIO = {0x3d6fa8d4, 0xfe05, 0x11d0, {0x9d, 0xda, 0x00, 0xc0, 0x4f, 0xd7, 0xba, 0x7c}};
static const GUID PAGEFAULT = {0x3d6fa8d3, 0xfe05, 0x11d0, {0x9d, 0xda, 0x00, 0xc0, 0x4f, 0xd7, 0xba, 0x7c}};
static const GUID FILEIO = {0x90cbdc39, 0x4a3e, 0x11d1, {0x84, 0xf4, 0x00, 0x00, 0xf8, 0x04, 0x64, 0xe3}};
static const uint32_t NONE = 0xFFFFFFFFu;

template <class T> static T at(const uint8_t* p, size_t n, size_t off) {
    T v{};
    if (off + sizeof(T) <= n) memcpy(&v, p + off, sizeof(T));
    return v;
}
static std::string wide_at(const uint8_t* p, size_t n, size_t off) {
    if (off >= n) return {};
    const wchar_t* w = reinterpret_cast<const wchar_t*>(p + off);
    size_t len = 0, max = (n - off) / 2;
    while (len < max && w[len]) len++;
    if (!len) return {};
    int m = WideCharToMultiByte(CP_UTF8, 0, w, (int)len, nullptr, 0, nullptr, nullptr);
    std::string s(m, '\0');
    WideCharToMultiByte(CP_UTF8, 0, w, (int)len, s.data(), m, nullptr, nullptr);
    return s;
}

struct Frame {
    long long start, end;
    bool hitch;
    std::unordered_map<uint32_t, long long> cpu, other;
    std::unordered_map<uint64_t, long long> gt_wait;   // reason << 32 | readier
    long long busy = 0;
    uint64_t disk_n = 0, disk_b = 0, all_disk_n = 0, all_disk_b = 0, fault_n = 0, fault_b = 0;
    std::unordered_map<uint64_t, uint64_t> files;
};
struct Thread {
    uint32_t pid = NONE;
    std::string name;
};
struct WaitState {
    long long off = -1;
    int reason = 0, state = 0;
    int ready = -1;   // the ReadyRec of this wait
};
struct ReadyRec {
    long long t;
    uint32_t readier;
    unsigned cpu;
    int stack = -1;
};
struct Wait {
    uint32_t tid;
    long long off, on;
    int reason, state, ready, stack = -1;
};
struct Sample {
    uint32_t frame, tid;
    int stack = -1;
    uint64_t ip;
};
struct Key {
    long long t;
    uint32_t tid;
    bool operator==(const Key& o) const { return t == o.t && tid == o.tid; }
};
struct KeyHash {
    size_t operator()(const Key& k) const { return std::hash<long long>()(k.t * 1000003LL ^ k.tid); }
};
// a stack event's destination: 0 a wait's stack, 1 a ready record's, 2 a sample's
struct Target {
    int kind, index;
};

static std::vector<Frame> frames;
static std::vector<long long> frame_ends;
static uint32_t game_pid = NONE, watched = NONE;
static std::wstring watched_name = L"GameThread";
static std::string watched_utf8;
static std::unordered_map<uint32_t, Thread> threads;
static std::unordered_map<uint32_t, std::string> processes;
struct Image {
    uint32_t pid;
    uint64_t base, size;
    std::string path;
};
static std::vector<Image> images;
static std::unordered_map<uint64_t, std::string> file_names;
static std::vector<std::pair<uint32_t, long long>> current;   // per cpu: thread, since
static std::unordered_map<uint32_t, WaitState> waiting;
static std::vector<ReadyRec> readies;
static std::vector<Wait> waits;
static std::vector<Sample> samples;
static std::unordered_map<Key, std::vector<Target>, KeyHash> pending;
static std::unordered_map<std::string, int> stack_ids;
static std::vector<std::vector<uint64_t>> stacks;
static uint64_t sample_count = 0, counts[8];
static long long freq = 0;
static int clock_type = 0;

static bool is_game(uint32_t tid) {
    auto it = threads.find(tid);
    return it != threads.end() && it->second.pid == game_pid;
}
// the frame holding t, or -1
static int frame_at(long long t) {
    auto it = std::upper_bound(frame_ends.begin(), frame_ends.end(), t);
    if (it == frame_ends.end()) return -1;
    int i = (int)(it - frame_ends.begin());
    return frames[i].start <= t ? i : -1;
}
// the first frame ending after t
static size_t first_after(long long t) {
    return (size_t)(std::upper_bound(frame_ends.begin(), frame_ends.end(), t) - frame_ends.begin());
}
static bool touches_hitch(long long t0, long long t1) {
    for (size_t i = first_after(t0); i < frames.size() && frames[i].start < t1; i++)
        if (frames[i].hitch) return true;
    return false;
}

static void remember(long long t, uint32_t tid, Target g);

static void account(uint32_t tid, long long since, long long t) {
    if (tid == 0 || t <= since) return;
    auto it = threads.find(tid);
    uint32_t pid = it == threads.end() ? NONE : it->second.pid;
    for (size_t i = first_after(since); i < frames.size() && frames[i].start < t; i++) {
        Frame& f = frames[i];
        long long dt = std::min(t, f.end) - std::max(since, f.start);
        if (dt <= 0) continue;
        f.busy += dt;
        if (pid == game_pid) f.cpu[tid] += dt;
        else f.other[pid] += dt;
    }
}

static void on_switch(long long t, unsigned cpu, uint32_t neu, uint32_t old, int reason, int state) {
    if (cpu >= current.size()) current.resize(cpu + 1, {NONE, 0});
    auto& cur = current[cpu];
    if (cur.first != NONE) account(cur.first, cur.second, t);
    cur = {neu, t};
    if (is_game(old)) {
        WaitState& w = waiting[old];
        w.off = t;
        w.reason = reason;
        w.state = state;
        w.ready = -1;
    }
    if (is_game(neu)) {
        auto it = waiting.find(neu);
        if (it != waiting.end() && it->second.off >= 0) {
            WaitState& w = it->second;
            long long dt = t - w.off;
            uint32_t readier = w.ready >= 0 ? readies[w.ready].readier : NONE;
            if (neu == watched)
                for (size_t i = first_after(w.off); i < frames.size() && frames[i].start < t; i++) {
                    long long d = std::min(t, frames[i].end) - std::max(w.off, frames[i].start);
                    if (d > 0) frames[i].gt_wait[((uint64_t)(uint32_t)w.reason << 32) | readier] += d;
                }
            bool keep = neu == watched ? dt * 2000 >= freq : (dt * 1000 >= freq && touches_hitch(w.off, t));
            if (keep) {
                waits.push_back({neu, w.off, t, w.reason, w.state, w.ready});
                remember(t, neu, {0, (int)waits.size() - 1});
            }
            w.off = -1;
            w.ready = -1;
        }
    }
}

static void on_ready(long long t, unsigned cpu, uint32_t tid) {
    if (!is_game(tid)) return;
    auto it = waiting.find(tid);
    if (it == waiting.end() || it->second.off < 0) return;
    uint32_t readier = cpu < current.size() ? current[cpu].first : NONE;
    readies.push_back({t, readier, cpu});
    it->second.ready = (int)readies.size() - 1;
    if (tid == watched || touches_hitch(it->second.off, t + 1))
        remember(t, readier, {1, (int)readies.size() - 1});
}

static void on_sample(long long t, uint32_t tid, uint64_t ip) {
    if (!is_game(tid)) return;
    int f = frame_at(t);
    if (f < 0) return;
    bool keep = tid == watched || frames[f].hitch || (sample_count++ % 8) == 0;
    if (!keep) return;
    samples.push_back({(uint32_t)f, tid, -1, ip});
    remember(t, tid, {2, (int)samples.size() - 1});
}

static int stack_id(const uint64_t* frames_, size_t count) {
    std::string raw(reinterpret_cast<const char*>(frames_), count * 8);
    auto s = stack_ids.find(raw);
    if (s != stack_ids.end()) return s->second;
    int id = (int)stacks.size();
    stacks.emplace_back(frames_, frames_ + count);
    stack_ids.emplace(std::move(raw), id);
    return id;
}
// An event in kernel mode gets its kernel stack at once and its user stack later, when the thread goes back to user
// mode (deferred user stack capture), as a second StackWalk event with the same time and thread: the parts are joined
// (kernel frames first), so a pending destination stays for PENDING_TICKS after its event.
static std::vector<std::pair<long long, Key>> pending_order;
static size_t pending_head = 0;
static int* target_slot(const Target& g) {
    return g.kind == 0 ? &waits[g.index].stack : g.kind == 1 ? &readies[g.index].stack : &samples[g.index].stack;
}
static void on_stack(long long t, uint32_t tid, const uint8_t* d, size_t n) {
    auto it = pending.find({t, tid});
    if (it == pending.end()) return;
    std::vector<uint64_t> part((n - 16) / 8);
    memcpy(part.data(), d + 16, part.size() * 8);
    for (const Target& g : it->second) {
        int* slot = target_slot(g);
        if (*slot < 0) *slot = stack_id(part.data(), part.size());
        else {
            std::vector<uint64_t> joined = stacks[*slot];
            joined.insert(joined.end(), part.begin(), part.end());
            *slot = stack_id(joined.data(), joined.size());
        }
    }
}
static void remember(long long t, uint32_t tid, Target g) {
    auto& v = pending[{t, tid}];
    if (v.empty()) pending_order.push_back({t, {t, tid}});
    v.push_back(g);
}
static void forget_old(long long now) {
    const long long horizon = freq / 2;   // 0.5 s: the user part comes when the thread is back in user mode
    while (pending_head < pending_order.size() && pending_order[pending_head].first < now - horizon) {
        pending.erase(pending_order[pending_head].second);
        pending_head++;
    }
    if (pending_head > (1u << 20)) {
        pending_order.erase(pending_order.begin(), pending_order.begin() + pending_head);
        pending_head = 0;
    }
}

static void WINAPI on_event(PEVENT_RECORD e) {
    if (e->EventHeader.Flags & EVENT_HEADER_FLAG_32_BIT_HEADER) return;
    const GUID& g = e->EventHeader.ProviderId;
    const uint8_t op = e->EventHeader.EventDescriptor.Opcode;
    const uint8_t ver = e->EventHeader.EventDescriptor.Version;
    const uint8_t* d = static_cast<const uint8_t*>(e->UserData);
    const size_t n = e->UserDataLength;
    const long long t = e->EventHeader.TimeStamp.QuadPart;
    const unsigned cpu = GetEventProcessorIndex(e);
    if ((++counts[7] & 4095) == 0) forget_old(t);
    if (g == THREAD) {
        if (op == 36 && n >= 24) {
            counts[0]++;
            on_switch(t, cpu, at<uint32_t>(d, n, 0), at<uint32_t>(d, n, 4), at<int8_t>(d, n, 12), at<int8_t>(d, n, 14));
        } else if (op == 50 && n >= 4) {
            counts[1]++;
            on_ready(t, cpu, at<uint32_t>(d, n, 0));
        } else if ((op == 1 || op == 3 || op == 72) && n >= 8) {   // Start, DCStart (name after 72 bytes), SetName
            uint32_t pid = at<uint32_t>(d, n, 0), tid = at<uint32_t>(d, n, 4);
            std::string name = wide_at(d, n, op == 72 ? 8 : 72);
            Thread& th = threads[tid];
            if (th.pid != pid) th.name.clear();
            th.pid = pid;
            if (!name.empty()) th.name = name;
            if (pid == game_pid && watched == NONE && th.name == watched_utf8) watched = tid;
        }
    } else if (g == PERFINFO) {
        if (op == 46 && n >= 12) {
            counts[2]++;
            on_sample(t, at<uint32_t>(d, n, 8), at<uint64_t>(d, n, 0));
        }
    } else if (g == STACKWALK) {
        if (op == 32 && n >= 24) {
            counts[3]++;
            on_stack((long long)at<uint64_t>(d, n, 0), at<uint32_t>(d, n, 12), d, n);
        }
    } else if (g == PROCESS) {
        if ((op == 1 || op == 3) && n >= 36) {
            uint32_t pid = at<uint32_t>(d, n, 8);
            size_t off = ver >= 4 ? 36 : 32;
            if (at<uint32_t>(d, n, off) == 0) off += 4;
            else {
                off += 16;
                off += 8 + 4 * (size_t)at<uint8_t>(d, n, off + 1);
            }
            std::string image;
            for (size_t i = off; i < n && d[i]; i++) image.push_back((char)d[i]);
            processes[pid] = image;
        }
    } else if (g == IMAGE) {
        if ((op == 10 || op == 3) && n >= 56) {
            uint32_t pid = at<uint32_t>(d, n, 16);
            if (pid == game_pid || pid == 0)
                images.push_back({pid, at<uint64_t>(d, n, 0), at<uint64_t>(d, n, 8), wide_at(d, n, 56)});
        }
    } else if (g == DISKIO) {
        if ((op == 10 || op == 11) && n >= 52) {
            counts[4]++;
            int f = frame_at(t);
            if (f >= 0) {
                uint32_t size = at<uint32_t>(d, n, 8);
                frames[f].all_disk_n++;
                frames[f].all_disk_b += size;
                if (is_game(at<uint32_t>(d, n, 48))) {
                    frames[f].disk_n++;
                    frames[f].disk_b += size;
                }
            }
        }
    } else if (g == PAGEFAULT) {
        if (op == 32 && n >= 40 && is_game(at<uint32_t>(d, n, 32))) {
            counts[5]++;
            int f = frame_at(t);
            if (f >= 0) {
                frames[f].fault_n++;
                frames[f].fault_b += at<uint32_t>(d, n, 36);
            }
        }
    } else if (g == FILEIO) {
        if ((op == 67 || op == 68) && n >= 40) {
            if (is_game(at<uint32_t>(d, n, 32))) {
                counts[6]++;
                int f = frame_at(t);
                if (f >= 0) frames[f].files[at<uint64_t>(d, n, 24)] += at<uint32_t>(d, n, 36);
            }
        } else if ((op == 0 || op == 32 || op == 35 || op == 36) && n >= 10) {
            file_names[at<uint64_t>(d, n, 0)] = wide_at(d, n, 8);
        }
    }
}

static void json_string(FILE* o, const std::string& s) {
    fputc('"', o);
    for (unsigned char ch : s) {
        if (ch == '"' || ch == '\\') fprintf(o, "\\%c", ch);
        else if (ch < 0x20) fprintf(o, "\\u%04x", ch);
        else fputc(ch, o);
    }
    fputc('"', o);
}

int wmain(int argc, wchar_t** argv) {
    if (argc < 4) {
        fprintf(stderr, "usage: etw_hitch trace.etl frames.txt out.json --pid N [--thread GameThread]\n");
        return 2;
    }
    for (int i = 4; i + 1 < argc; i++) {
        if (!wcscmp(argv[i], L"--pid")) game_pid = (uint32_t)wcstoul(argv[i + 1], nullptr, 10);
        if (!wcscmp(argv[i], L"--thread")) watched_name = argv[i + 1];
    }
    {
        int m = WideCharToMultiByte(CP_UTF8, 0, watched_name.c_str(), -1, nullptr, 0, nullptr, nullptr);
        watched_utf8.resize(m - 1);
        WideCharToMultiByte(CP_UTF8, 0, watched_name.c_str(), -1, watched_utf8.data(), m, nullptr, nullptr);
    }
    FILE* in = _wfopen(argv[2], L"rb");
    if (!in) {
        fprintf(stderr, "cannot read %ls\n", argv[2]);
        return 1;
    }
    long long a, b;
    int h;
    while (fscanf(in, "%lld %lld %d", &a, &b, &h) == 3) frames.push_back({a, b, h != 0});
    fclose(in);
    std::sort(frames.begin(), frames.end(), [](const Frame& x, const Frame& y) { return x.start < y.start; });
    for (size_t i = 1; i < frames.size(); i++)   // frames never overlap (Present to Present)
        frames[i].start = std::max(frames[i].start, frames[i - 1].end);
    for (const Frame& f : frames) frame_ends.push_back(f.end);

    EVENT_TRACE_LOGFILEW lf{};
    lf.LogFileName = argv[1];
    lf.ProcessTraceMode = PROCESS_TRACE_MODE_EVENT_RECORD | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
    lf.EventRecordCallback = on_event;
    TRACEHANDLE th = OpenTraceW(&lf);
    if (th == INVALID_PROCESSTRACE_HANDLE) {
        fprintf(stderr, "OpenTrace failed: %lu\n", GetLastError());
        return 1;
    }
    clock_type = (int)lf.LogfileHeader.ReservedFlags;
    freq = lf.LogfileHeader.PerfFreq.QuadPart;
    if (clock_type != 1) {
        fprintf(stderr, "the trace's clock is %d, not QPC: the frames cannot be placed on it\n", clock_type);
        return 1;
    }
    ULONG rc = ProcessTrace(&th, 1, nullptr, nullptr);
    CloseTrace(th);

    FILE* o = _wfopen(argv[3], L"wb");
    if (!o) {
        fprintf(stderr, "cannot write %ls\n", argv[3]);
        return 1;
    }
    static char buffer[1 << 22];
    setvbuf(o, buffer, _IOFBF, sizeof buffer);
    fprintf(o, "{\"clock\":%d,\"freq\":%lld,\"pid\":%u,\"watched\":%u,\n\"threads\":[", clock_type, freq, game_pid,
            watched);
    bool first = true;
    for (auto& [tid, t] : threads) {
        fprintf(o, "%s[%u,%u,", first ? "" : ",", tid, t.pid);
        json_string(o, t.name);
        fputc(']', o);
        first = false;
    }
    fprintf(o, "],\n\"processes\":[");
    first = true;
    for (auto& [pid, name] : processes) {
        fprintf(o, "%s[%u,", first ? "" : ",", pid);
        json_string(o, name);
        fputc(']', o);
        first = false;
    }
    fprintf(o, "],\n\"images\":[");
    first = true;
    for (const Image& im : images) {
        fprintf(o, "%s[%u,%llu,%llu,", first ? "" : ",", im.pid, (unsigned long long)im.base,
                (unsigned long long)im.size);
        json_string(o, im.path);
        fputc(']', o);
        first = false;
    }
    fprintf(o, "],\n\"frames\":[\n");
    std::unordered_map<uint64_t, bool> used_files;
    for (size_t i = 0; i < frames.size(); i++) {
        const Frame& f = frames[i];
        fprintf(o, "%s{\"start\":%lld,\"end\":%lld,\"busy\":%lld,\"cpu\":[", i ? ",\n" : "", f.start, f.end, f.busy);
        first = true;
        for (auto& [k, v] : f.cpu) {
            fprintf(o, "%s[%u,%lld]", first ? "" : ",", k, v);
            first = false;
        }
        fprintf(o, "],\"other\":[");
        first = true;
        for (auto& [k, v] : f.other) {
            fprintf(o, "%s[%u,%lld]", first ? "" : ",", k, v);
            first = false;
        }
        fprintf(o, "],\"gtWait\":[");
        first = true;
        for (auto& [k, v] : f.gt_wait) {
            fprintf(o, "%s[%u,%u,%lld]", first ? "" : ",", (uint32_t)(k >> 32), (uint32_t)k, v);
            first = false;
        }
        fprintf(o, "],\"disk\":[%llu,%llu,%llu,%llu],\"faults\":[%llu,%llu],\"files\":[",
                (unsigned long long)f.disk_n, (unsigned long long)f.disk_b, (unsigned long long)f.all_disk_n,
                (unsigned long long)f.all_disk_b, (unsigned long long)f.fault_n, (unsigned long long)f.fault_b);
        first = true;
        for (auto& [k, v] : f.files) {
            fprintf(o, "%s[%llu,%llu]", first ? "" : ",", (unsigned long long)k, (unsigned long long)v);
            used_files[k] = true;
            first = false;
        }
        fprintf(o, "]}");
    }
    fprintf(o, "],\n\"waits\":[\n");
    for (size_t i = 0; i < waits.size(); i++) {
        const Wait& w = waits[i];
        const ReadyRec* r = w.ready >= 0 ? &readies[w.ready] : nullptr;
        fprintf(o, "%s[%u,%lld,%lld,%d,%d,%lld,%lld,%d,%d,%d]", i ? ",\n" : "", w.tid, w.off, w.on, w.reason, w.state,
                r ? r->t : -1LL, r ? (long long)(int32_t)r->readier : -1LL, r ? (int)r->cpu : -1, w.stack,
                r ? r->stack : -1);
    }
    fprintf(o, "],\n\"samples\":[\n");
    for (size_t i = 0; i < samples.size(); i++)
        fprintf(o, "%s[%u,%u,%d,%llu]", i ? ",\n" : "", samples[i].frame, samples[i].tid, samples[i].stack,
                (unsigned long long)samples[i].ip);
    fprintf(o, "],\n\"stacks\":[\n");
    for (size_t i = 0; i < stacks.size(); i++) {
        fprintf(o, "%s[", i ? ",\n" : "");
        for (size_t j = 0; j < stacks[i].size(); j++)
            fprintf(o, "%s%llu", j ? "," : "", (unsigned long long)stacks[i][j]);
        fputc(']', o);
    }
    fprintf(o, "],\n\"files\":[");
    first = true;
    for (auto& [k, _] : used_files) {
        auto it = file_names.find(k);
        fprintf(o, "%s[%llu,", first ? "" : ",", (unsigned long long)k);
        json_string(o, it == file_names.end() ? std::string() : it->second);
        fputc(']', o);
        first = false;
    }
    fprintf(o, "]}\n");
    fclose(o);
    fprintf(stderr,
            "frames %zu, switches %llu, readies %llu, samples %llu (kept %zu), stacks %llu (unique %zu), waits %zu, "
            "watched thread %u (rc %lu)\n",
            frames.size(), counts[0], counts[1], counts[2], samples.size(), counts[3], stacks.size(), waits.size(),
            watched, rc);
    return rc == ERROR_SUCCESS ? 0 : 1;
}
