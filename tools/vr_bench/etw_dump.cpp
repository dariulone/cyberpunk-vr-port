// etw_dump.exe: the kernel events of a wpr trace (CPU + DiskIO + FileIO profiles) as text lines for hitch_etw.py.
// tracerpt leaves the context switches undecoded on this Windows (Thread v5 CSwitch: "DataSize=28"), so this reads the
// trace itself (OpenTrace / ProcessTrace, raw timestamps: QPC ticks when the trace's clock is QPC, wpr's default) and
// decodes the few classic kernel events it needs by their documented x64 layouts.
//
//   etw_dump.exe trace.etl out.txt [--pid N]
//
// Lines (tab-separated, times in the trace's raw clock):
//   H clock freq                      clock type (1 QPC, 2 system time, 3 CPU cycles), its frequency
//   P pid parent image                a process (start or rundown)
//   T pid tid name                    a thread (start / rundown / SetName; name may be empty)
//   I pid base size path              an image
//   S t cpu tid ip                    a CPU sample (1 ms of one core)
//   C t cpu new old reason state wait a context switch: the thread switched in, the one out, its wait reason and state
//   R t cpu tid                       a thread readied (by whatever ran on that cpu at t)
//   K t pid tid ip ip ...             a stack (StackWalk) of the event at time t on thread tid (--pid: that process's only)
//   D t tid bytes offset fobj resp w  a disk I/O (resp: its response time in clock ticks, w 1 for a write)
//   F t tid fobj fkey bytes offset w  a file read / write
//   N fobj name                       a file object's / key's name
//   G t tid va fobj bytes             a hard page fault
#include <windows.h>
#include <evntrace.h>
#include <evntcons.h>
#include <cstdio>
#include <cstdint>
#include <cstring>
#include <cwchar>
#include <string>
#include <vector>

#pragma comment(lib, "advapi32.lib")

static FILE* out;
static uint32_t only_pid = 0xFFFFFFFFu;
static uint64_t counts[16];

static const GUID THREAD = {0x3d6fa8d1, 0xfe05, 0x11d0, {0x9d, 0xda, 0x00, 0xc0, 0x4f, 0xd7, 0xba, 0x7c}};
static const GUID PROCESS = {0x3d6fa8d0, 0xfe05, 0x11d0, {0x9d, 0xda, 0x00, 0xc0, 0x4f, 0xd7, 0xba, 0x7c}};
static const GUID IMAGE = {0x2cb15d1d, 0x5fc1, 0x11d2, {0xab, 0xe1, 0x00, 0xa0, 0xc9, 0x11, 0xf5, 0x18}};
static const GUID PERFINFO = {0xce1dbfb4, 0x137e, 0x4da6, {0x87, 0xb0, 0x3f, 0x59, 0xaa, 0x10, 0x2c, 0xbc}};
static const GUID STACKWALK = {0xdef2fe46, 0x7bd6, 0x4b80, {0xbd, 0x94, 0xf5, 0x7f, 0xe2, 0x0d, 0x0c, 0xe3}};
static const GUID DISKIO = {0x3d6fa8d4, 0xfe05, 0x11d0, {0x9d, 0xda, 0x00, 0xc0, 0x4f, 0xd7, 0xba, 0x7c}};
static const GUID PAGEFAULT = {0x3d6fa8d3, 0xfe05, 0x11d0, {0x9d, 0xda, 0x00, 0xc0, 0x4f, 0xd7, 0xba, 0x7c}};
static const GUID FILEIO = {0x90cbdc39, 0x4a3e, 0x11d1, {0x84, 0xf4, 0x00, 0x00, 0xf8, 0x04, 0x64, 0xe3}};

// thread -> process, for the --pid filter of stacks (threads are announced before their events: rundown first)
static std::vector<uint32_t> thread_pid(1 << 20, 0xFFFFFFFFu);
static uint32_t pid_of(uint32_t tid) {
    return tid / 4 < thread_pid.size() ? thread_pid[tid / 4] : 0xFFFFFFFFu;
}
static void set_pid(uint32_t tid, uint32_t pid) {
    if (tid / 4 < thread_pid.size()) thread_pid[tid / 4] = pid;
}

template <class T> static T at(const uint8_t* p, size_t n, size_t off) {
    T v{};
    if (off + sizeof(T) <= n) memcpy(&v, p + off, sizeof(T));
    return v;
}
static std::string utf8(const wchar_t* w, size_t max_chars) {
    size_t len = 0;
    while (len < max_chars && w[len]) len++;
    if (!len) return {};
    int n = WideCharToMultiByte(CP_UTF8, 0, w, (int)len, nullptr, 0, nullptr, nullptr);
    std::string s(n, '\0');
    WideCharToMultiByte(CP_UTF8, 0, w, (int)len, s.data(), n, nullptr, nullptr);
    for (char& ch : s)
        if (ch == '\t' || ch == '\n' || ch == '\r') ch = ' ';
    return s;
}
static std::string wide_at(const uint8_t* p, size_t n, size_t off) {
    if (off >= n) return {};
    return utf8(reinterpret_cast<const wchar_t*>(p + off), (n - off) / 2);
}

static void WINAPI on_event(PEVENT_RECORD e) {
    const GUID& g = e->EventHeader.ProviderId;
    const uint8_t op = e->EventHeader.EventDescriptor.Opcode;
    const uint8_t ver = e->EventHeader.EventDescriptor.Version;   // Process: the SID's offset
    const uint8_t* d = static_cast<const uint8_t*>(e->UserData);
    const size_t n = e->UserDataLength;
    const long long t = e->EventHeader.TimeStamp.QuadPart;
    const unsigned cpu = GetEventProcessorIndex(e);
    if (e->EventHeader.Flags & EVENT_HEADER_FLAG_32_BIT_HEADER) return;
    if (g == THREAD) {
        if (op == 36 && n >= 24) {   // CSwitch
            counts[0]++;
            fprintf(out, "C\t%lld\t%u\t%u\t%u\t%d\t%d\t%u\n", t, cpu, at<uint32_t>(d, n, 0), at<uint32_t>(d, n, 4),
                    (int)at<int8_t>(d, n, 12), (int)at<int8_t>(d, n, 14), at<uint32_t>(d, n, 16));
        } else if (op == 50 && n >= 4) {   // ReadyThread
            counts[1]++;
            fprintf(out, "R\t%lld\t%u\t%u\n", t, cpu, at<uint32_t>(d, n, 0));
        } else if ((op == 1 || op == 3) && n >= 8) {   // Start, DCStart (72 fixed bytes, then the thread's name)
            uint32_t pid = at<uint32_t>(d, n, 0), tid = at<uint32_t>(d, n, 4);
            set_pid(tid, pid);
            fprintf(out, "T\t%u\t%u\t%s\n", pid, tid, wide_at(d, n, 72).c_str());
        } else if (op == 72 && n >= 8) {   // SetName
            fprintf(out, "T\t%u\t%u\t%s\n", at<uint32_t>(d, n, 0), at<uint32_t>(d, n, 4), wide_at(d, n, 8).c_str());
        }
    } else if (g == PERFINFO) {
        if (op == 46 && n >= 12) {   // SampledProfile
            counts[2]++;
            fprintf(out, "S\t%lld\t%u\t%u\t%llx\n", t, cpu, at<uint32_t>(d, n, 8),
                    (unsigned long long)at<uint64_t>(d, n, 0));
        }
    } else if (g == STACKWALK) {
        if (op == 32 && n >= 24) {
            uint32_t pid = at<uint32_t>(d, n, 8), tid = at<uint32_t>(d, n, 12);
            if (only_pid != 0xFFFFFFFFu && pid != only_pid) return;
            counts[3]++;
            fprintf(out, "K\t%lld\t%u\t%u", (long long)at<uint64_t>(d, n, 0), pid, tid);
            for (size_t off = 16; off + 8 <= n; off += 8)
                fprintf(out, "\t%llx", (unsigned long long)at<uint64_t>(d, n, off));
            fputc('\n', out);
        }
    } else if (g == PROCESS) {
        if ((op == 1 || op == 3) && n >= 36) {
            uint32_t pid = at<uint32_t>(d, n, 8), parent = at<uint32_t>(d, n, 12);
            size_t sid = ver >= 4 ? 36 : 32;
            // the SID: 0 (4 bytes) or a TOKEN_USER (2 pointers) followed by the SID itself
            size_t off = sid;
            if (at<uint32_t>(d, n, off) == 0) off += 4;
            else {
                off += 16;
                off += 8 + 4 * (size_t)at<uint8_t>(d, n, off + 1);
            }
            std::string image;
            for (size_t i = off; i < n && d[i]; i++) image.push_back((char)d[i]);
            fprintf(out, "P\t%u\t%u\t%s\n", pid, parent, image.c_str());
        }
    } else if (g == IMAGE) {
        if ((op == 10 || op == 3) && n >= 56) {
            fprintf(out, "I\t%u\t%llx\t%llx\t%s\n", at<uint32_t>(d, n, 16), (unsigned long long)at<uint64_t>(d, n, 0),
                    (unsigned long long)at<uint64_t>(d, n, 8), wide_at(d, n, 56).c_str());
        }
    } else if (g == DISKIO) {
        if ((op == 10 || op == 11) && n >= 52) {
            counts[4]++;
            fprintf(out, "D\t%lld\t%u\t%u\t%llu\t%llx\t%llu\t%d\n", t, at<uint32_t>(d, n, 48), at<uint32_t>(d, n, 8),
                    (unsigned long long)at<uint64_t>(d, n, 16), (unsigned long long)at<uint64_t>(d, n, 24),
                    (unsigned long long)at<uint64_t>(d, n, 40), op == 11 ? 1 : 0);
        }
    } else if (g == PAGEFAULT) {
        if (op == 32 && n >= 40) {   // HardFault
            counts[5]++;
            fprintf(out, "G\t%lld\t%u\t%llx\t%llx\t%u\n", t, at<uint32_t>(d, n, 32),
                    (unsigned long long)at<uint64_t>(d, n, 16), (unsigned long long)at<uint64_t>(d, n, 24),
                    at<uint32_t>(d, n, 36));
        }
    } else if (g == FILEIO) {
        if ((op == 67 || op == 68) && n >= 40) {   // Read, Write
            counts[6]++;
            fprintf(out, "F\t%lld\t%u\t%llx\t%llx\t%u\t%llu\t%d\n", t, at<uint32_t>(d, n, 32),
                    (unsigned long long)at<uint64_t>(d, n, 16), (unsigned long long)at<uint64_t>(d, n, 24),
                    at<uint32_t>(d, n, 36), (unsigned long long)at<uint64_t>(d, n, 0), op == 68 ? 1 : 0);
        } else if ((op == 0 || op == 32 || op == 35 || op == 36) && n >= 10) {   // Name, FileCreate, Delete, Rundown
            fprintf(out, "N\t%llx\t%s\n", (unsigned long long)at<uint64_t>(d, n, 0), wide_at(d, n, 8).c_str());
        } else if (op == 64 && n >= 34) {   // Create: the path it was opened by
            fprintf(out, "N\t%llx\t%s\n", (unsigned long long)at<uint64_t>(d, n, 8), wide_at(d, n, 32).c_str());
        }
    }
}

int wmain(int argc, wchar_t** argv) {
    if (argc < 3) {
        fprintf(stderr, "usage: etw_dump trace.etl out.txt [--pid N]\n");
        return 2;
    }
    for (int i = 3; i + 1 < argc; i++)
        if (!wcscmp(argv[i], L"--pid")) only_pid = (uint32_t)wcstoul(argv[i + 1], nullptr, 10);
    out = _wfopen(argv[2], L"wb");
    if (!out) {
        fprintf(stderr, "cannot write %ls\n", argv[2]);
        return 1;
    }
    static char buffer[1 << 22];
    setvbuf(out, buffer, _IOFBF, sizeof buffer);
    EVENT_TRACE_LOGFILEW lf{};
    lf.LogFileName = argv[1];
    lf.ProcessTraceMode = PROCESS_TRACE_MODE_EVENT_RECORD | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
    lf.EventRecordCallback = on_event;
    TRACEHANDLE h = OpenTraceW(&lf);
    if (h == INVALID_PROCESSTRACE_HANDLE) {
        fprintf(stderr, "OpenTrace failed: %lu\n", GetLastError());
        return 1;
    }
    fprintf(out, "H\t%lu\t%lld\n", lf.LogfileHeader.ReservedFlags, lf.LogfileHeader.PerfFreq.QuadPart);
    ULONG rc = ProcessTrace(&h, 1, nullptr, nullptr);
    CloseTrace(h);
    fclose(out);
    fprintf(stderr, "switches %llu readies %llu samples %llu stacks %llu disk %llu faults %llu file %llu (rc %lu)\n",
            counts[0], counts[1], counts[2], counts[3], counts[4], counts[5], counts[6], rc);
    return rc == ERROR_SUCCESS ? 0 : 1;
}
