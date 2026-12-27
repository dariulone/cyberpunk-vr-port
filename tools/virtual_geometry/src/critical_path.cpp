// What a frame's critical path runs for on the processor, out of the scheduler's own events (needs an elevated shell).
//
//   critical_path record OUT.etl              context switches and wake-ups of the whole machine until a line comes in
//   critical_path analyse IN.etl PID FRAMES OUT     FRAMES: lines "present interval_us tag", the time of QueryPerformanceCounter
//   critical_path profile OUT.etl             the same trace with where every core was, 8192 times a second
//   critical_path where IN.etl PID FRAMES OUT      of such a one, by tag: how often an address was run on the path, and in all
//   critical_path selftest FOLDER             threads whose work is known: the numbers have to be theirs
//
// From the moment a frame is given to Present it is gone back in time along whoever was waited for: the thread that ran
// until then; where it was woken by another thread of the game, that one from the moment it did so; where it was woken by
// something else (the graphics card's or a timer's interrupt, another process), itself before it began to wait. That goes on
// to the present before. What the threads on the way ran for is the path's processor time; the rest of the interval is what
// they were ready but had no core, and what they waited from outside. Work is what all threads of the game ran for.
//
// The engine gives the frame to Present in a job, on whichever of its threads takes it: DXGI's own events, recorded with the
// others, say which. A thread that took a job without having waited for one was busy with something else until then, and that
// is what the path goes on with: the job could not begin before.
#define NOMINMAX
#include <windows.h>
#include <evntrace.h>
#include <evntcons.h>

#include <algorithm>
#include <array>
#include <atomic>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <map>
#include <string>
#include <thread>
#include <unordered_map>
#include <vector>

#pragma comment(lib, "advapi32.lib")

namespace {
constexpr GUID kThread = {0x3d6fa8d1, 0xfe05, 0x11d0, {0x9d, 0xda, 0x00, 0xc0, 0x4f, 0xd7, 0xba, 0x7c}};
constexpr GUID kPerfInfo = {0xce1dbfb4, 0x137e, 0x4da6, {0x87, 0xb0, 0x3f, 0x59, 0xaa, 0x10, 0x2c, 0xbc}};
constexpr GUID kDxgi = {0xca11c036, 0x0102, 0x4a2d, {0xa6, 0xad, 0xf0, 0x3c, 0xfe, 0xd5, 0xd3, 0xc9}};  // Microsoft-Windows-DXGI
constexpr wchar_t kSession[] = L"CyberpunkVR critical path";

struct Properties {
    EVENT_TRACE_PROPERTIES p{};
    wchar_t session[64]{};
    wchar_t file[1024]{};
    explicit Properties(const wchar_t* to = nullptr) {
        p.Wnode.BufferSize = sizeof *this;
        p.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        p.Wnode.ClientContext = 1;  // QueryPerformanceCounter
        p.Wnode.Guid = {0x5f1d6c1a, 0x0f0e, 0x4b0e, {0x9b, 0x5a, 0x3c, 0x36, 0x7a, 0x11, 0x52, 0x51}};
        p.BufferSize = 1024;
        p.MinimumBuffers = 64;
        p.MaximumBuffers = 256;
        p.LogFileMode = EVENT_TRACE_FILE_MODE_SEQUENTIAL | EVENT_TRACE_SYSTEM_LOGGER_MODE;
        p.EnableFlags = EVENT_TRACE_FLAG_CSWITCH | EVENT_TRACE_FLAG_DISPATCHER | EVENT_TRACE_FLAG_THREAD | EVENT_TRACE_FLAG_PROCESS;
        p.LoggerNameOffset = offsetof(Properties, session);
        p.LogFileNameOffset = offsetof(Properties, file);
        if (to) wcsncpy_s(file, to, _TRUNCATE);
    }
};
bool stop(ULONG* lost = nullptr) {
    Properties q;
    const ULONG rc = ControlTraceW(0, kSession, &q.p, EVENT_TRACE_CONTROL_STOP);
    if (lost) *lost = q.p.EventsLost + q.p.LogBuffersLost + q.p.RealTimeBuffersLost;
    return rc == ERROR_SUCCESS;
}
/// Samples of where the cores are need a right this process may have, and has to ask for.
bool may_sample() {
    HANDLE token = nullptr;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &token)) return false;
    TOKEN_PRIVILEGES p{1, {{{}, SE_PRIVILEGE_ENABLED}}};
    const bool ok = LookupPrivilegeValueW(nullptr, L"SeSystemProfilePrivilege", &p.Privileges[0].Luid) && AdjustTokenPrivileges(token, false, &p, 0, nullptr, nullptr) && GetLastError() == ERROR_SUCCESS;
    CloseHandle(token);
    TRACE_PROFILE_INTERVAL every{0, 1221};
    return ok && TraceSetInformation(0, TraceSampledProfileIntervalInfo, &every, sizeof every) == ERROR_SUCCESS;
}
bool start(const wchar_t* to, bool sampled = false) {
    stop();  // one that a failed run left behind
    Properties q(to);
    if (sampled) {
        if (!may_sample()) return std::fprintf(stderr, "no samples: %lu\n", GetLastError()), false;
        q.p.EnableFlags |= EVENT_TRACE_FLAG_PROFILE;
    }
    TRACEHANDLE h = 0;
    const ULONG rc = StartTraceW(&h, kSession, &q.p);
    if (rc != ERROR_SUCCESS) return std::fprintf(stderr, "StartTrace: %lu%s\n", rc, rc == ERROR_ACCESS_DENIED ? " (an elevated shell is needed)" : ""), false;
    const ULONG also = EnableTraceEx2(h, &kDxgi, EVENT_CONTROL_CODE_ENABLE_PROVIDER, TRACE_LEVEL_VERBOSE, 0, 0, 0, nullptr);
    if (also != ERROR_SUCCESS) return std::fprintf(stderr, "EnableTraceEx2 of DXGI: %lu\n", also), stop(), false;
    return true;
}

struct Run {
    int64_t in, out;
    int64_t woken;    // when it was made ready for this run; 0: it was not (it had been put off its core)
    uint32_t waker;   // by that thread; 0: not by a thread
};
struct Trace {
    std::unordered_map<uint32_t, std::vector<Run>> runs;
    std::unordered_map<uint32_t, uint32_t> process;
    std::unordered_map<uint32_t, std::string> names;
    std::unordered_map<uint32_t, std::pair<int64_t, uint32_t>> ready;
    std::vector<uint32_t> on;  // the thread on every core
    std::vector<std::array<int64_t, 3>> presents;   // begun: when, by which process and thread
    std::unordered_map<uint32_t, std::vector<std::pair<int64_t, uint64_t>>> samples;  // by thread: when, where
    int64_t frequency = 0, first = 0, last = 0;
    uint64_t switches = 0, wakes = 0;
};
Trace* g_trace;

template <class T>
T at(const uint8_t* p, size_t n, size_t off) {
    T v{};
    if (off + sizeof(T) <= n) std::memcpy(&v, p + off, sizeof(T));
    return v;
}
void WINAPI on_event(PEVENT_RECORD e) {
    Trace& t = *g_trace;
    if (e->EventHeader.ProviderId == kDxgi) {
        const USHORT id = e->EventHeader.EventDescriptor.Id;
        if (id == 42 || id == 55) t.presents.push_back({e->EventHeader.TimeStamp.QuadPart, e->EventHeader.ProcessId, e->EventHeader.ThreadId});
        return;
    }
    if (e->EventHeader.ProviderId == kPerfInfo) {
        if (e->EventHeader.EventDescriptor.Opcode == 46)
            t.samples[at<uint32_t>(static_cast<const uint8_t*>(e->UserData), e->UserDataLength, 8)].push_back({e->EventHeader.TimeStamp.QuadPart, at<uint64_t>(static_cast<const uint8_t*>(e->UserData), e->UserDataLength, 0)});
        return;
    }
    if (!(e->EventHeader.ProviderId == kThread)) return;
    const auto* d = static_cast<const uint8_t*>(e->UserData);
    const size_t n = e->UserDataLength;
    const int64_t now = e->EventHeader.TimeStamp.QuadPart;
    const unsigned core = GetEventProcessorIndex(e);
    if (t.on.size() <= core) t.on.resize(core + 1);
    switch (e->EventHeader.EventDescriptor.Opcode) {
        case 36: {  // a switch: the new thread, the old one
            if (n < 24) return;
            ++t.switches;
            if (!t.first) t.first = now;
            t.last = now;
            const uint32_t in = at<uint32_t>(d, n, 0), out = at<uint32_t>(d, n, 4);
            if (out) {
                auto& r = t.runs[out];
                if (r.empty()) r.push_back({t.first, now, 0, 0});  // it ran when the trace began
                else r.back().out = now;
            }
            t.on[core] = in;
            if (in) {
                auto& r = t.runs[in];
                Run run{now, INT64_MAX, 0, 0};
                if (auto w = t.ready.find(in); w != t.ready.end()) {
                    // (the wake-up of this wait, not of one before)
                    if (r.empty() || w->second.first >= r.back().in) run.woken = w->second.first, run.waker = w->second.second;
                    t.ready.erase(w);
                }
                r.push_back(run);
            }
            break;
        }
        case 50: {  // made ready, by what runs on this core; bit 0 of the flags: by an interrupt's deferred work
            if (n < 4) return;
            ++t.wakes;
            const bool interrupt = at<uint8_t>(d, n, 6) & 1;
            t.ready[at<uint32_t>(d, n, 0)] = {now, interrupt ? 0 : t.on[core]};
            break;
        }
        case 1:
        case 3:
        case 72: {  // a thread begins, was there before, gets a name
            if (n < 8) return;
            const uint32_t tid = at<uint32_t>(d, n, 4);
            t.process[tid] = at<uint32_t>(d, n, 0);
            const size_t off = e->EventHeader.EventDescriptor.Opcode == 72 ? 8 : 72;
            std::string name;
            for (size_t i = off; i + 2 <= n; i += 2) {
                const auto c = at<uint16_t>(d, n, i);
                if (!c) break;
                name.push_back(c < 128 && c != ' ' && c != '\t' ? char(c) : '_');
            }
            if (!name.empty()) t.names[tid] = name;
            break;
        }
        default: break;
    }
}
bool read(const wchar_t* path, Trace& t) {
    g_trace = &t;
    EVENT_TRACE_LOGFILEW lf{};
    lf.LogFileName = const_cast<wchar_t*>(path);
    lf.ProcessTraceMode = PROCESS_TRACE_MODE_EVENT_RECORD | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
    lf.EventRecordCallback = on_event;
    TRACEHANDLE h = OpenTraceW(&lf);
    if (h == INVALID_PROCESSTRACE_HANDLE) return std::fprintf(stderr, "OpenTrace: %lu\n", GetLastError()), false;
    t.frequency = lf.LogfileHeader.PerfFreq.QuadPart;
    const ULONG rc = ProcessTrace(&h, 1, nullptr, nullptr);
    CloseTrace(h);
    for (auto& [tid, r] : t.runs)
        if (!r.empty() && r.back().out == INT64_MAX) r.back().out = t.last;
    std::fprintf(stderr, "%llu switches, %llu wake-ups, %.1f s\n", (unsigned long long)t.switches, (unsigned long long)t.wakes, double(t.last - t.first) / double(t.frequency));
    return rc == ERROR_SUCCESS;
}

/// A wait that goes round instead of sleeping, as the port wrote it down (cvr-render game_thread_queues.rs): `by` ended it, 0:
/// nobody knows. The scheduler has it as work.
struct Idle {
    int64_t from, until;
    uint32_t by;
};
std::unordered_map<uint32_t, std::vector<Idle>> g_idle;  // by thread, in order
/// The last of a thread's that began before `at`.
const Idle* idle_before(uint32_t tid, int64_t at) {
    const auto found = g_idle.find(tid);
    if (found == g_idle.end()) return nullptr;
    auto it = std::lower_bound(found->second.begin(), found->second.end(), at, [](const Idle& i, int64_t when) { return i.from < when; });
    return it == found->second.begin() ? nullptr : &*std::prev(it);
}
struct Path {
    int64_t running = 0, ready = 0, outside = 0, unknown = 0, round = 0;  // round: went round, and for whom is not known
    unsigned hops = 0;
    std::map<uint32_t, int64_t> by;  // by thread
    struct Part {
        uint32_t tid;
        int64_t from, to;
    };
    std::vector<Part> parts;  // what ran, the last first
};
/// The path that ends with `tid` at `end`, back to `begin`.
Path walk(const Trace& t, uint32_t pid, uint32_t tid, int64_t begin, int64_t end) {
    Path p;
    int64_t now = end;
    for (int step = 0; now > begin && step < 1'000'000; ++step) {
        const auto found = t.runs.find(tid);
        if (found == t.runs.end()) break;
        const auto& runs = found->second;
        auto it = std::lower_bound(runs.begin(), runs.end(), now, [](const Run& r, int64_t at) { return r.in < at; });
        if (it == runs.begin()) break;
        --it;
        if (it->out < now) {  // it was not running: something outside went on
            p.outside += now - std::max(it->out, begin);
            now = it->out;
            continue;
        }
        const Idle* idle = idle_before(tid, now);
        const int64_t since = idle ? std::min(std::max({it->in, begin, idle->until}), now) : std::max(it->in, begin);
        const int64_t ran = now - since;
        p.running += ran;
        p.by[tid] += ran;
        p.parts.push_back({tid, since, now});
        if (idle && since > begin && since == std::min(idle->until, now) && since > it->in) {
            now = since;
            const auto of = t.process.find(idle->by);
            if (idle->by && idle->by != tid && of != t.process.end() && of->second == pid) {
                tid = idle->by;
                ++p.hops;
            } else {
                p.round += now - std::max(idle->from, begin);
                now = std::min(now - 1, idle->from);
            }
            continue;
        }
        now = it->in;
        if (now <= begin) return p;
        const int64_t before = it == runs.begin() ? t.first : std::prev(it)->out;
        if (!it->woken || it->woken < before) {  // put off its core, or it gave it up
            p.ready += now - std::max(before, begin);
            now = before;
            continue;
        }
        p.ready += now - std::max(it->woken, begin);
        now = it->woken;
        const auto of = t.process.find(it->waker);
        if (it->waker && it->waker != tid && of != t.process.end() && of->second == pid) {
            tid = it->waker;
            ++p.hops;
        } else {
            p.outside += std::max<int64_t>(0, now - std::max(before, begin));
            now = std::min(now, before);
        }
    }
    p.unknown = std::max<int64_t>(0, now - begin);
    return p;
}
int64_t work(const Trace& t, uint32_t pid, int64_t begin, int64_t end) {
    int64_t sum = 0;
    for (const auto& [tid, runs] : t.runs) {
        const auto of = t.process.find(tid);
        if (of == t.process.end() || of->second != pid) continue;
        for (auto it = std::lower_bound(runs.begin(), runs.end(), begin, [](const Run& r, int64_t at) { return r.out <= at; }); it != runs.end() && it->in < end; ++it)
            sum += std::min(it->out, end) - std::max(it->in, begin);
        if (const auto idle = g_idle.find(tid); idle != g_idle.end())
            for (const Idle& i : idle->second) {
                if (i.until <= begin || i.from >= end) continue;
                for (auto it = std::lower_bound(runs.begin(), runs.end(), std::max(i.from, begin), [](const Run& r, int64_t at) { return r.out <= at; }); it != runs.end() && it->in < std::min(i.until, end); ++it)
                    sum -= std::min({it->out, end, i.until}) - std::max({it->in, begin, i.from});
            }
    }
    return sum;
}
struct Frame {
    int64_t present, interval_us;
    std::string tag;
    uint32_t tid = 0;  // whoever called Present
};
bool runs_at(const Trace& t, uint32_t tid, int64_t at) {
    const auto found = t.runs.find(tid);
    if (found == t.runs.end()) return false;
    auto it = std::lower_bound(found->second.begin(), found->second.end(), at, [](const Run& r, int64_t when) { return r.in <= when; });
    return it != found->second.begin() && std::prev(it)->out >= at;
}
/// The port's mark is made where the game calls Present, DXGI's event a little later in the same call: the first one of the
/// game's after the mark and before the next, by a thread that ran at the mark.
void presenters(const Trace& t, uint32_t pid, std::vector<Frame>& frames) {
    auto presents = t.presents;
    std::sort(presents.begin(), presents.end());
    for (size_t i = 0; i < frames.size(); ++i) {
        Frame& f = frames[i];
        const int64_t end = std::min(i + 1 < frames.size() ? frames[i + 1].present : INT64_MAX, f.present + t.frequency);
        for (auto p = std::lower_bound(presents.begin(), presents.end(), std::array<int64_t, 3>{f.present, 0, 0}); !f.tid && p != presents.end() && (*p)[0] < end; ++p)
            if (uint32_t((*p)[1]) == pid && runs_at(t, uint32_t((*p)[2]), f.present)) f.tid = uint32_t((*p)[2]);
    }
}
int analyse(const wchar_t* etl, uint32_t pid, std::vector<Frame> frames, FILE* out) {
    Trace t;
    if (!read(etl, t)) return 1;
    presenters(t, pid, frames);
    size_t looked = 0, known = 0;
    std::map<uint32_t, size_t> who;
    for (const Frame& f : frames)
        if (f.present > t.first && f.present < t.last) ++looked, known += f.tid != 0, ++who[f.tid];
    std::fprintf(stderr, "%zu presents of any process; whoever called it is known for %zu of %zu frames, %zu threads\n", t.presents.size(), known, looked, who.size() - who.count(0));
    std::fprintf(stderr, "%zu threads that go round\n", g_idle.size());
    if (known == 0 || double(known) < 0.95 * double(looked)) return std::fprintf(stderr, "that is not enough\n"), 1;
    const double ms = 1000.0 / double(t.frequency);
    // CRITICAL_PATH_PARTS: a file for what ran on the path: the frame, the thread, from, until
    const wchar_t* parts_to = _wgetenv(L"CRITICAL_PATH_PARTS");
    FILE* parts = parts_to ? _wfopen(parts_to, L"w") : nullptr;
    std::fprintf(out, "tag\tpresent\tinterval\tcritical\tready\toutside\tunknown\twork\thops\tround\tthreads\n");
    for (size_t i = 1; i < frames.size(); ++i) {
        const Frame &a = frames[i - 1], &b = frames[i];
        if (!b.tid || a.tag != b.tag || a.present <= t.first || b.present >= t.last || b.present <= a.present) continue;
        if (std::llabs(int64_t(double(b.present - a.present) * ms * 1000) - b.interval_us) > 1000 && b.interval_us) continue;  // a frame between them is missing
        const Path p = walk(t, pid, b.tid, a.present, b.present);
        std::fprintf(out, "%s\t%lld\t%.4f\t%.4f\t%.4f\t%.4f\t%.4f\t%.4f\t%u\t%.4f\t", b.tag.c_str(), (long long)b.present, double(b.present - a.present) * ms, double(p.running) * ms,
                     double(p.ready) * ms, double(p.outside) * ms, double(p.unknown) * ms, double(work(t, pid, a.present, b.present)) * ms, p.hops, double(p.round) * ms);
        if (parts)
            for (const auto& x : p.parts) std::fprintf(parts, "%lld %u %lld %lld\n", (long long)b.present, x.tid, (long long)x.from, (long long)x.to);
        std::vector<std::pair<int64_t, uint32_t>> by;
        for (auto [id, n] : p.by) by.push_back({n, id});
        std::sort(by.rbegin(), by.rend());
        for (size_t k = 0; k < by.size() && k < 6; ++k) std::fprintf(out, "%s%s:%.3f", k ? "," : "", t.names[by[k].second].empty() ? "?" : t.names[by[k].second].c_str(), double(by[k].first) * ms);
        std::fputc('\n', out);
    }
    if (parts) std::fclose(parts);
    return 0;
}

int where(const wchar_t* etl, uint32_t pid, std::vector<Frame> frames, FILE* out) {
    Trace t;
    if (!read(etl, t)) return 1;
    presenters(t, pid, frames);
    struct Seen {
        uint64_t path = 0, all = 0;
    };
    std::map<std::pair<std::string, uint64_t>, Seen> found;
    std::map<std::string, size_t> looked;
    // CRITICAL_PATH_THREADS: by thread, too
    const bool by_thread = _wgetenv(L"CRITICAL_PATH_THREADS") != nullptr;
    auto tagged = [&](const std::string& tag, uint32_t tid) { return by_thread ? tag + "/" + t.names[tid] : tag; };
    for (auto& [tid, s] : t.samples) std::sort(s.begin(), s.end());
    const wchar_t* parts_to = _wgetenv(L"CRITICAL_PATH_PARTS");  // here: the thread, when and where, of every sample on the path
    FILE* parts = parts_to ? _wfopen(parts_to, L"w") : nullptr;
    // CRITICAL_PATH_SAMPLES: every sample of the game's: the frame, the thread, when, where, 1: on the path; first the threads' names
    const wchar_t* samples_to = _wgetenv(L"CRITICAL_PATH_SAMPLES");
    FILE* samples = samples_to ? _wfopen(samples_to, L"w") : nullptr;
    if (samples)
        for (const auto& [tid, name] : t.names)
            if (const auto of = t.process.find(tid); of != t.process.end() && of->second == pid) std::fprintf(samples, "#%u %s\n", tid, name.c_str());
    auto each = [&](uint32_t tid, int64_t from, int64_t to, auto&& f) {
        const auto s = t.samples.find(tid);
        if (s == t.samples.end()) return;
        for (auto it = std::lower_bound(s->second.begin(), s->second.end(), std::pair<int64_t, uint64_t>{from, 0}); it != s->second.end() && it->first < to; ++it) f(it->second);
    };
    for (size_t i = 1; i < frames.size(); ++i) {
        const Frame &a = frames[i - 1], &b = frames[i];
        if (!b.tid || a.tag != b.tag || a.present <= t.first || b.present >= t.last || b.present <= a.present) continue;
        ++looked[b.tag];
        if (samples) {
            const Path path = walk(t, pid, b.tid, a.present, b.present);
            for (const auto& [tid, s] : t.samples) {
                if (const auto of = t.process.find(tid); of == t.process.end() || of->second != pid) continue;
                for (auto it = std::lower_bound(s.begin(), s.end(), std::pair<int64_t, uint64_t>{a.present, 0}); it != s.end() && it->first < b.present; ++it) {
                    bool on = false;
                    for (const auto& p : path.parts) on |= p.tid == tid && it->first >= p.from && it->first < p.to;
                    std::fprintf(samples, "%lld %u %lld %llx %d\n", (long long)b.present, tid, (long long)it->first, (unsigned long long)it->second, int(on));
                }
            }
        }
        if (parts)
            for (const auto& p : walk(t, pid, b.tid, a.present, b.present).parts)
                for (const auto& [at, ip] : t.samples[p.tid])
                    if (at >= p.from && at < p.to) std::fprintf(parts, "%lld %u %lld %llx\n", (long long)b.present, p.tid, (long long)at, (unsigned long long)ip);
        for (const auto& p : walk(t, pid, b.tid, a.present, b.present).parts) each(p.tid, p.from, p.to, [&](uint64_t ip) { ++found[{tagged(b.tag, p.tid), ip}].path; });
        for (const auto& [tid, s] : t.samples)
            if (const auto of = t.process.find(tid); of != t.process.end() && of->second == pid) each(tid, a.present, b.present, [&, id = tid](uint64_t ip) { ++found[{tagged(b.tag, id), ip}].all; });
    }
    for (const auto& [tag, n] : looked) std::fprintf(out, "%s\tframes\t%zu\t0\n", tag.c_str(), n);
    for (const auto& [at, n] : found) std::fprintf(out, "%s\t%llx\t%llu\t%llu\n", at.first.c_str(), (unsigned long long)at.second, (unsigned long long)n.path, (unsigned long long)n.all);
    if (parts) std::fclose(parts);
    if (samples) std::fclose(samples);
    return looked.empty();
}

int64_t clock_now() {
    LARGE_INTEGER v;
    QueryPerformanceCounter(&v);
    return v.QuadPart;
}
void spin(double milliseconds) {  // by the clock: while it is put off its core that goes on, and the path has it as `ready`
    LARGE_INTEGER f;
    QueryPerformanceFrequency(&f);
    const int64_t until = clock_now() + int64_t(milliseconds * double(f.QuadPart) / 1000);
    while (clock_now() < until) {}
}
/// A made-up game: every frame the presenting thread wakes a worker and waits for it (5 ms), works itself (3 ms), and sleeps
/// 4 ms, for which nobody works. Beside them a thread that nobody waits for works all the time.
int selftest(const std::wstring& folder) {
    const std::wstring etl = folder + L"\\selftest.etl";
    spin(0.1);
    if (!start(etl.c_str())) return 1;
    HANDLE go = CreateEventW(nullptr, false, false, nullptr), done = CreateEventW(nullptr, false, false, nullptr);
    std::atomic<bool> over{false};
    std::thread worker([&] {
        SetThreadDescription(GetCurrentThread(), L"worker");
        while (WaitForSingleObject(go, INFINITE) == WAIT_OBJECT_0 && !over) spin(5), SetEvent(done);
    });
    std::thread other([&] {
        SetThreadDescription(GetCurrentThread(), L"other");
        while (!over) spin(1);
    });
    SetThreadDescription(GetCurrentThread(), L"presenter");
    std::vector<Frame> frames;
    int64_t last = 0;
    LARGE_INTEGER f;
    QueryPerformanceFrequency(&f);
    for (int i = 0; i < 60; ++i) {
        SetEvent(go);
        if (i % 2) {  // every other time it goes round, as the game does
            const int64_t from = clock_now();
            while (WaitForSingleObject(done, 0) != WAIT_OBJECT_0) {}
            g_idle[GetCurrentThreadId()].push_back({from, clock_now(), GetThreadId(worker.native_handle())});
        } else {
            WaitForSingleObject(done, INFINITE);
        }
        spin(3);
        Sleep(4);
        const int64_t now = clock_now();
        frames.push_back({now, last ? (now - last) * 1'000'000 / f.QuadPart : 0, "test", GetCurrentThreadId()});
        last = now;
        spin(0.05);
    }
    over = true;
    SetEvent(go);
    worker.join();
    other.join();
    ULONG lost = 0;
    stop(&lost);
    FILE* out = std::tmpfile();
    if (lost || analyse(etl.c_str(), GetCurrentProcessId(), frames, out)) return std::printf("FAILED: %lu events lost\n", lost), 1;
    std::rewind(out);
    char line[1024];
    std::vector<double> critical, both, outside, all, interval;
    bool named = true;
    while (std::fgets(line, sizeof line, out)) {
        double i, c, r, o, u, w;
        long long at;
        if (std::sscanf(line, "test\t%lld\t%lf\t%lf\t%lf\t%lf\t%lf\t%lf", &at, &i, &c, &r, &o, &u, &w) != 7) continue;
        interval.push_back(i), critical.push_back(c), outside.push_back(o), all.push_back(w);
        both.push_back(c + r);
        if (critical.size() % 20 == 1) std::printf("  %s", line);
        named &= std::strstr(line, "worker:") && std::strstr(line, "presenter:") && !std::strstr(line, "other:");
    }
    std::fclose(out);
    DeleteFileW(etl.c_str());
    auto median = [](std::vector<double> v) { return std::nth_element(v.begin(), v.begin() + v.size() / 2, v.end()), v[v.size() / 2]; };
    if (critical.size() < 50) return std::printf("FAILED: %zu frames\n", critical.size()), 1;
    const double c = median(critical), b = median(both), o = median(outside), w = median(all), i = median(interval);
    std::printf("made-up frames of 5 ms by a worker, 3.05 ms by the presenting thread, 4 ms (and a tick) of sleep, a thread nobody waits for:\n"
                "interval %.2f, critical %.2f, with what it was ready for a core %.2f (8.05 is right), outside %.2f, work %.2f\n", i, c, b, o, w);
    const bool ok = named && b > 8.03 && b < 8.35 && c > 7 && c <= b && std::abs(b + o - i) < 0.1 && w > c + i * 0.7 && w < c + i + 0.5;
    std::printf("%s\n", ok ? "the path is the one that was made" : "FAILED");
    return ok ? 0 : 1;
}
}  // namespace

int wmain(int argc, wchar_t** argv) {
    const std::wstring what = argc > 1 ? argv[1] : L"";
    if ((what == L"record" || what == L"profile") && argc == 3) {
        if (!start(argv[2], what == L"profile")) return 1;
        std::puts("recording");
        std::fflush(stdout);
        char line[16];
        if (!std::fgets(line, sizeof line, stdin)) std::fputs("nobody there any more\n", stderr);
        ULONG lost = 0;
        const bool ok = stop(&lost);
        std::printf("lost %lu\n", lost);
        return ok && !lost ? 0 : 1;
    }
    if ((what == L"analyse" || what == L"where") && (argc == 6 || argc == 7)) {
        std::vector<Frame> frames;
        FILE* in = _wfopen(argv[4], L"r");
        if (!in) return std::fprintf(stderr, "no frames\n"), 1;
        long long at, us;
        char tag[256];
        while (std::fscanf(in, "%lld %lld %255s", &at, &us, tag) == 3) frames.push_back({at, us, tag, 0});
        std::fclose(in);
        if (argc == 7) {  // the waits that go round: from, until, ended by, which thread
            FILE* rounds = _wfopen(argv[6], L"r");
            if (!rounds) return std::fprintf(stderr, "no waits\n"), 1;
            long long from, until;
            unsigned by, tid;
            while (std::fscanf(rounds, "%lld %lld %u %u", &from, &until, &by, &tid) == 4) g_idle[tid].push_back({from, until, by});
            std::fclose(rounds);
        }
        FILE* out = _wfopen(argv[5], L"w");
        if (!out) return std::fprintf(stderr, "cannot write\n"), 1;
        const int rc = (what == L"where" ? where : analyse)(argv[2], uint32_t(wcstoul(argv[3], nullptr, 10)), frames, out);
        std::fclose(out);
        return rc;
    }
    if (what == L"selftest" && argc == 3) return selftest(argv[2]);
    std::fputs("critical_path record OUT.etl | profile OUT.etl | analyse IN.etl PID FRAMES OUT [WAITS] | where IN.etl PID FRAMES OUT [WAITS] | selftest FOLDER\n", stderr);
    return 2;
}
