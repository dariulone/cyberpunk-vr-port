"""HITCH ANALYSIS of a hitch_bench run with --etw: what the machine did in the frames that froze.

    py -3.13 -B tools/vr_bench/hitch_etw.py build/vr-bench/<stamp>-hitch-<label> [--top 8] [--keep-etl]

etw_hitch.exe (tools/vr_bench/build_etw_dump.bat) reads trace.etl in one pass on the trace's raw clock -- QPC, the clock
of the frame profiler's Present times -- with every frame of hitch.json as an interval, and accounts per frame from the
context switches (exact, not sampled): the CPU of every thread of the game and of every other process; the game
thread's waits (how long, the wait reason, the thread that readied it: a job worker, an I/O thread, a DPC; the stack it
waited on and the readier's stack); CPU samples with stacks; the game's disk reads, file reads by file, hard faults.
This script names the stacks (game functions from the IDA function table of 2.5, functions.tsv; the port's from its
PDB; system DLLs by their exports through dbghelp) and compares the hitch frames (over twice the window's median
interval and 12 ms over it) with the normal ones; the worst hitches are listed one by one.
Result: hitch_etw.json and hitch_etw.md beside hitch.json; the trace is deleted afterwards unless --keep-etl.
"""
import argparse
import bisect
import ctypes as c
import ctypes.wintypes as w
import json
import os
import re
import statistics
import subprocess
from collections import Counter, defaultdict
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
TOOL = HERE / 'etw_hitch.exe'
FUNCTIONS = [ROOT / 'build/patchday/ida/2.5/functions.tsv', Path(r'X:\Dev\CyberpunkVRPort\build\patchday\ida\2.5\functions.tsv')]
GAME_EXE = 'cyberpunk2077.exe'
KERNEL = 0xFFFF800000000000
# KWAIT_REASON
WAIT_REASONS = ['Executive', 'FreePage', 'PageIn', 'PoolAllocation', 'DelayExecution', 'Suspended', 'UserRequest',
                'WrExecutive', 'WrFreePage', 'WrPageIn', 'WrPoolAllocation', 'WrDelayExecution', 'WrSuspended',
                'WrUserRequest', 'WrEventPair', 'WrQueue', 'WrLpcReceive', 'WrLpcReply', 'WrVirtualMemory',
                'WrPageOut', 'WrRendezvous', 'WrKeyedEvent', 'WrTerminated', 'WrProcessInSwap', 'WrCpuRateControl',
                'WrCalloutStack', 'WrKernel', 'WrResource', 'WrPushLock', 'WrMutex', 'WrQuantumEnd', 'WrDispatchInt',
                'WrPreempted', 'WrYieldExecution', 'WrFastMutex', 'WrGuardedMutex', 'WrRundown', 'WrAlertByThreadId',
                'WrDeferredPreempt', 'WrPhysicalFault', 'WrIoRing', 'WrMdlCache', 'WrRcu']


def reason_name(r):
    return WAIT_REASONS[r] if 0 <= r < len(WAIT_REASONS) else str(r)


def thread_class(name):
    """Workers of one pool count as one class: redDispatcher12 -> redDispatcher#."""
    return re.sub(r'\d+$', '#', name or '?')


# ---- symbols ------------------------------------------------------------------------------------------------------
def dos_devices():
    k = c.WinDLL('kernel32')
    out = {}
    buf = c.create_unicode_buffer(1024)
    for letter in 'CDEFGHIJKLMNOPQRSTUVWXYZ':
        if k.QueryDosDeviceW(f'{letter}:', buf, 1024):
            out[buf.value] = f'{letter}:'
    return out


DEVICES = None


def dos_path(path):
    global DEVICES
    if DEVICES is None:
        DEVICES = dos_devices()
    for dev, letter in DEVICES.items():
        if path.startswith(dev + '\\'):
            return letter + path[len(dev):]
    if path.lower().startswith('\\systemroot\\'):
        return os.environ.get('SystemRoot', r'C:\Windows') + path[11:]
    return path


class ExeFunctions:
    def __init__(self):
        path = next((p for p in FUNCTIONS if p.exists()), None)
        self.starts, self.ends, self.names = [], [], []
        if path:
            with open(path, encoding='utf-8') as f:
                for line in f:
                    a, b, n = line.rstrip('\n').split('\t')
                    self.starts.append(int(a, 16)); self.ends.append(int(b, 16)); self.names.append(n)

    def name(self, rva):
        i = bisect.bisect_right(self.starts, rva) - 1
        if i >= 0 and rva < self.ends[i]:
            return self.names[i]
        return 'exe+%x' % rva


class Symbolizer:
    """Addresses of the game's process (and module names of the kernel's): the exe by the IDA table, every other
    module by dbghelp (its PDB beside it, else its exports)."""
    class Symbol(c.Structure):
        _fields_ = [('size', w.ULONG), ('type', w.ULONG), ('reserved', c.c_ulonglong * 2), ('index', w.ULONG),
                    ('bytes', w.ULONG), ('base', c.c_ulonglong), ('flags', w.ULONG), ('value', c.c_ulonglong),
                    ('address', c.c_ulonglong), ('register', w.ULONG), ('scope', w.ULONG), ('tag', w.ULONG),
                    ('length', w.ULONG), ('maxLength', w.ULONG), ('name', c.c_char * 512)]

    def __init__(self, modules, symbols_dir=None):
        # a module with a copy in symbols_dir (the run's own DLL and PDB, hitch_bench --etw) is named from the copy
        copies = {p.name.lower(): p for p in Path(symbols_dir).glob('*.dll')} if symbols_dir else {}
        modules = [(b, s, str(copies.get(Path(p.replace('\\', '/')).name.lower(), p))) for b, s, p in modules]
        self.mods = sorted(modules)       # (base, size, path)
        self.bases = [m[0] for m in self.mods]
        self.exe = ExeFunctions()
        self.d = c.WinDLL('dbghelp', use_last_error=True)
        self.h = c.c_void_p(0x48495443)
        d = self.d
        d.SymInitializeW.argtypes = [c.c_void_p, w.LPCWSTR, w.BOOL]
        d.SymLoadModuleExW.argtypes = [c.c_void_p, w.HANDLE, w.LPCWSTR, w.LPCWSTR, c.c_ulonglong, w.DWORD, c.c_void_p,
                                       w.DWORD]
        d.SymLoadModuleExW.restype = c.c_ulonglong
        d.SymFromAddr.argtypes = [c.c_void_p, c.c_ulonglong, c.POINTER(c.c_ulonglong), c.POINTER(Symbolizer.Symbol)]
        d.SymSetOptions(2 | 4 | 0x80000)
        d.SymInitializeW(self.h, str(symbols_dir) if symbols_dir else None, False)
        self.loaded = set()
        self.cache = {}

    def kernel_symbols(self, cache):
        """Kernel modules named by function too: the PDBs from Microsoft's symbol server (cached in `cache`) through the
        game's own dbghelp + symsrv (bin/x64); the system dbghelp has no symsrv beside it."""
        game_dbghelp = Path(r'C:\Program Files (x86)\Steam\steamapps\common\Cyberpunk 2077\bin\x64\dbghelp.dll')
        if not game_dbghelp.exists():
            return False
        k = c.WinDLL(str(game_dbghelp), use_last_error=True)
        k.SymInitializeW.argtypes = self.d.SymInitializeW.argtypes
        k.SymLoadModuleExW.argtypes = self.d.SymLoadModuleExW.argtypes
        k.SymLoadModuleExW.restype = c.c_ulonglong
        k.SymFromAddr.argtypes = self.d.SymFromAddr.argtypes
        k.SymSetOptions(2 | 4 | 0x80000)
        Path(cache).mkdir(parents=True, exist_ok=True)
        self.kh = c.c_void_p(0x4B45524E)
        if not k.SymInitializeW(self.kh, f'srv*{cache}*https://msdl.microsoft.com/download/symbols', False):
            return False
        self.k = k
        self.kloaded = set()
        return True

    def module(self, ip):
        i = bisect.bisect_right(self.bases, ip) - 1
        if i >= 0 and ip < self.mods[i][0] + self.mods[i][1]:
            return self.mods[i]
        return None

    def name(self, ip):
        if ip in self.cache:
            return self.cache[ip]
        m = self.module(ip)
        if not m:
            v = 'kernel?' if ip >= KERNEL else '?'
        else:
            base, size, path = m
            short = Path(path.replace('\\', '/')).name
            if ip >= KERNEL:
                v = f'[{short}]'
                if getattr(self, 'k', None) is not None:
                    if base not in self.kloaded:
                        self.kloaded.add(base)
                        if os.path.exists(path):
                            self.k.SymLoadModuleExW(self.kh, None, path, None, base, size, None, 0)
                    s = Symbolizer.Symbol()
                    s.size, s.maxLength = 88, 511
                    disp = c.c_ulonglong(0)
                    if self.k.SymFromAddr(self.kh, ip, c.byref(disp), c.byref(s)):
                        v = f'[{short}]!{s.name.decode(errors="replace")}'
            elif short.lower() == GAME_EXE:
                v = self.exe.name(ip - base)
            else:
                if base not in self.loaded:
                    self.loaded.add(base)
                    if os.path.exists(path):
                        self.d.SymLoadModuleExW(self.h, None, path, None, base, size, None, 0)
                s = Symbolizer.Symbol()
                s.size, s.maxLength = 88, 511
                disp = c.c_ulonglong(0)
                if self.d.SymFromAddr(self.h, ip, c.byref(disp), c.byref(s)):
                    v = f'{short}!{s.name.decode(errors="replace")}'
                else:
                    v = f'{short}+{ip - base:x}'
        self.cache[ip] = v
        return v


# ---- the analysis -------------------------------------------------------------------------------------------------
def frame_rows(hitch, freq):
    """hitch.json's frames in time order with their window and the hitch flag."""
    rows = []
    for wi, win in enumerate(hitch['windows']):
        frames = win.get('frames') or []
        iv = [f['interval'] for f in frames]
        if len(iv) < 10:
            continue
        med = statistics.median(iv)
        limit = max(2.0 * med, med + 12.0)
        for i, f in enumerate(frames):
            end = f['present']
            start = frames[i - 1]['present'] if i else end - int(f['interval'] * freq / 1000)
            rows.append(dict(window=wi, start=start, end=end, interval=f['interval'], hitch=f['interval'] > limit,
                             median=med, profile=f))
    rows.sort(key=lambda r: r['start'])
    return rows


def analyse(run_dir, top=8, keep_etl=False, kernel=True):
    run_dir = Path(run_dir)
    hitch = json.loads((run_dir / 'hitch.json').read_text(encoding='utf-8'))
    pid = hitch['meta']['pid']
    freq = hitch['meta'].get('clockStart', {}).get('qpcFrequency') or 10_000_000
    rows = frame_rows(hitch, freq)
    account = run_dir / 'etw_hitch.json'
    if not account.exists():
        if not TOOL.exists():
            raise SystemExit(f'{TOOL} missing: run tools/vr_bench/build_etw_dump.bat')
        frames_txt = run_dir / 'frames.txt'
        frames_txt.write_text(''.join(f'{r["start"]} {r["end"]} {int(r["hitch"])}\n' for r in rows), encoding='ascii')
        r = subprocess.run([str(TOOL), str(run_dir / 'trace.etl'), str(frames_txt), str(account), '--pid', str(pid)],
                           capture_output=True, text=True)
        print(r.stderr.strip())
        if r.returncode:
            raise SystemExit('etw_hitch failed')
    a = json.loads(account.read_text(encoding='utf-8'))
    if a['freq'] != freq:
        raise SystemExit(f'the trace clock ({a["freq"]} Hz) is not the game\'s QPC ({freq} Hz)')
    if len(a['frames']) != len(rows):
        raise SystemExit('the account and hitch.json disagree on the frames')
    threads = {t[0]: (t[1], t[2]) for t in a['threads']}
    procs = {p[0]: p[1] for p in a['processes']}
    files = {f[0]: f[1] for f in a['files']}
    gt = a['watched']
    symbols_dir = run_dir / 'symbols'
    if not symbols_dir.exists():
        print('note: no symbols/ in the run: the port is named from the installed DLL and PDB, which may be newer')
    sym = Symbolizer([(im[1], im[2], dos_path(im[3])) for im in a['images']], symbols_dir if symbols_dir.exists() else None)
    if kernel and not sym.kernel_symbols(Path(os.environ.get('LOCALAPPDATA', str(run_dir))) / 'vr_bench' / 'symcache'):
        print('note: no kernel symbols (the game\'s dbghelp + symsrv not found)')
    stacks = a['stacks']
    ms = lambda ticks: ticks * 1000.0 / freq
    for r, f in zip(rows, a['frames']):
        r['acc'] = f

    def tname(tid):
        if tid is None or tid < 0:
            return '?'
        if tid == 0:
            return 'idle/DPC'
        tp = threads.get(tid)
        if not tp:
            return f'?({tid})'
        owner = '' if tp[0] == pid else f'{procs.get(tp[0], tp[0])}:'
        return f'{owner}{tp[1] or "?"}({tid})'

    def tclass(tid):
        if tid is None or tid < 0:
            return '?'
        if tid == 0:
            return 'idle/DPC'
        tp = threads.get(tid)
        if not tp:
            return '?'
        owner = '' if tp[0] == pid else f'{procs.get(tp[0], tp[0])}:'
        return owner + thread_class(tp[1])

    def names(stack_id, depth=10, user_only=True):
        """The stack's user frames, innermost first; a stack with none (the sample came in kernel mode and its user
        part never arrived) by its kernel frames."""
        if stack_id is None or stack_id < 0:
            return []
        frames_ = stacks[stack_id]
        if user_only and all(ip >= KERNEL for ip in frames_):
            user_only = False
        out = []
        for ip in frames_:
            if user_only and ip >= KERNEL:
                continue
            n = sym.name(ip)
            if not out or out[-1] != n:
                out.append(n)
            if len(out) >= depth:
                break
        return out

    def kernel_modules(stack_id):
        if stack_id is None or stack_id < 0:
            return []
        return list(dict.fromkeys(sym.name(ip) for ip in stacks[stack_id] if ip >= KERNEL))

    hitches = [r for r in rows if r['hitch']]
    normal = [r for r in rows if not r['hitch']]
    frame_index = {id(r): i for i, r in enumerate(rows)}

    # samples per frame index
    samples_by_frame = defaultdict(list)
    for fi, tid, sid, ip in a['samples']:
        samples_by_frame[fi].append((tid, sid, ip))
    # waits overlapping each frame
    starts = [r['start'] for r in rows]
    waits_by_frame = defaultdict(list)
    for wt in a['waits']:
        tid, off, on, reason, state, ready, readier, rcpu, wstack, rstack = wt
        i = max(0, bisect.bisect_right(starts, off) - 1)
        while i < len(rows) and rows[i]['start'] < on:
            if rows[i]['end'] > off:
                waits_by_frame[i].append(wt)
            i += 1

    def per_class(rs):
        acc = Counter()
        for r in rs:
            for tid, t in r['acc']['cpu']:
                acc[thread_class(threads.get(tid, (None, '?'))[1])] += t
        n = max(1, len(rs))
        return {k: ms(v) / n for k, v in acc.most_common(25)}

    def per_process(rs):
        acc = Counter()
        for r in rs:
            for p_, t in r['acc']['other']:
                acc[procs.get(p_, str(p_))] += t
        n = max(1, len(rs))
        return {k: ms(v) / n for k, v in acc.most_common(12)}

    def gt_split(rs):
        run = sum(dict(r['acc']['cpu']).get(gt, 0) for r in rs)
        by_reason, by_readier = Counter(), Counter()
        for r in rs:
            for reason, readier, t in r['acc']['gtWait']:
                by_reason[reason_name(reason)] += t
                by_readier[tclass(readier if readier != 0xFFFFFFFF else -1)] += t
        n = max(1, len(rs))
        frame = sum(r['interval'] for r in rs) / n
        return dict(frameMs=frame, runMs=ms(run) / n, waitByReason={k: ms(v) / n for k, v in by_reason.most_common(8)},
                    waitByReadier={k: ms(v) / n for k, v in by_readier.most_common(10)})

    def functions(rs, which, depth=40):
        """Inclusive samples per function (each function once per stack), per frame: which = 'gt' or 'others'."""
        acc = Counter()
        for r in rs:
            for tid, sid, ip in samples_by_frame[frame_index[id(r)]]:
                if (tid == gt) != (which == 'gt'):
                    continue
                acc.update(set(names(sid, depth)))
        n = max(1, len(rs))
        return [(k, v / n) for k, v in acc.most_common(30)]

    def io(rs):
        n = max(1, len(rs))
        by_file = Counter()
        for r in rs:
            for key, b in r['acc']['files']:
                by_file[Path((files.get(key) or f'key {key:x}').replace('\\', '/')).name] += b
        d = [r['acc']['disk'] for r in rs]
        return dict(gameDiskReads=sum(x[0] for x in d) / n, gameDiskMB=sum(x[1] for x in d) / n / 1e6,
                    allDiskMB=sum(x[3] for x in d) / n / 1e6, hardFaults=sum(r['acc']['faults'][0] for r in rs) / n,
                    filesMB={k: v / n / 1e6 for k, v in by_file.most_common(8)})

    def busy(rs):
        n = max(1, len(rs))
        return sum(ms(r['acc']['busy']) / max(1e-6, r['interval']) for r in rs) / n   # cores busy on average

    def frame_detail(r):
        i = frame_index[id(r)]
        acc = r['acc']
        cpu = sorted(((ms(t), tname(tid)) for tid, t in acc['cpu']), reverse=True)[:top]
        other = sorted(((ms(t), procs.get(p_, str(p_))) for p_, t in acc['other'] if procs.get(p_) != 'Idle'),
                       reverse=True)[:5]
        gt_waits, other_waits = [], []
        for wt in sorted(waits_by_frame[i], key=lambda x: -(min(x[2], r['end']) - max(x[1], r['start']))):
            tid, off, on, reason, state, ready, readier, rcpu, wstack, rstack = wt
            inside = ms(min(on, r['end']) - max(off, r['start']))
            row = dict(thread=tname(tid), ms=ms(on - off), inFrameMs=inside, reason=reason_name(reason),
                       readyToRunMs=ms(on - ready) if ready >= 0 else None, readier=tname(readier),
                       waitStack=names(wstack, 9), readyStack=names(rstack, 9),
                       readyKernel=kernel_modules(rstack)[:6])
            if tid == gt:
                if len(gt_waits) < 5:
                    gt_waits.append(row)
            elif len(other_waits) < 6 and inside >= 0.25 * r['interval']:
                other_waits.append(row)
        fn = Counter()
        fn_other = Counter()
        for tid, sid, ip in samples_by_frame[i]:
            (fn if tid == gt else fn_other).update(set(names(sid, 40)))
        by_file = Counter()
        for key, b in acc['files']:
            by_file[Path((files.get(key) or f'key {key:x}').replace('\\', '/')).name] += b
        pr = r['profile']
        return dict(window=hitch['windows'][r['window']]['name'], interval=r['interval'], median=r['median'],
                    game=pr['game'], renderCpu=pr['renderCpu'], renderSpan=pr['renderSpan'], gpu=pr['gpu'],
                    atSeconds=ms(r['end'] - rows[0]['start']) / 1000, gtRunMs=ms(dict(acc['cpu']).get(gt, 0)),
                    coresBusy=ms(acc['busy']) / max(1e-6, r['interval']), threads=cpu, otherProcesses=other,
                    gtWaits=gt_waits, otherWaits=other_waits, gtFunctions=fn.most_common(14),
                    otherFunctions=fn_other.most_common(14),
                    disk=dict(reads=acc['disk'][0], MB=acc['disk'][1] / 1e6, allMB=acc['disk'][3] / 1e6),
                    faults=acc['faults'][0], files={k: v / 1e6 for k, v in by_file.most_common(5)})

    def part(rs):
        return dict(frames=len(rs), coresBusy=busy(rs), cpuByClass=per_class(rs), processes=per_process(rs),
                    gt=gt_split(rs), gtFunctions=functions(rs, 'gt'), otherFunctions=functions(rs, 'others'), io=io(rs))

    result = dict(run=str(run_dir), gameThread=tname(gt), frames=len(rows), hitchFrames=len(hitches),
                  hitch=part(hitches), normal=part(normal),
                  worst=[frame_detail(r) for r in sorted(hitches, key=lambda r: -r['interval'])[:top]])
    (run_dir / 'hitch_etw_result.json').write_text(json.dumps(result, indent=1), encoding='utf-8')
    md = render(result)
    (run_dir / 'hitch_etw.md').write_text(md, encoding='utf-8')
    if not keep_etl:
        (run_dir / 'trace.etl').unlink(missing_ok=True)
        for p in run_dir.glob('trace.etl.NGENPDB'):
            import shutil
            shutil.rmtree(p, ignore_errors=True)
    return result, md


def render(res):
    f2 = lambda v: f'{v:.2f}'
    L = [f'# Hitch analysis: {res["run"]}', '',
         f'{res["frames"]} frames, {res["hitchFrames"]} hitches; game thread {res["gameThread"]}; cores busy per frame: '
         f'hitch {res["hitch"]["coresBusy"]:.1f}, normal {res["normal"]["coresBusy"]:.1f}', '',
         '## CPU ms per frame: hitch frames vs normal frames', '',
         '| game thread class | hitch | normal |', '|---|---:|---:|']
    keys = list(dict.fromkeys(list(res['hitch']['cpuByClass']) + list(res['normal']['cpuByClass'])))[:22]
    for k in keys:
        L.append(f'| {k} | {f2(res["hitch"]["cpuByClass"].get(k, 0))} | {f2(res["normal"]["cpuByClass"].get(k, 0))} |')
    L += ['', '| other process | hitch | normal |', '|---|---:|---:|']
    keys = list(dict.fromkeys(list(res['hitch']['processes']) + list(res['normal']['processes'])))[:12]
    for k in keys:
        L.append(f'| {k} | {f2(res["hitch"]["processes"].get(k, 0))} | {f2(res["normal"]["processes"].get(k, 0))} |')
    for name in ('hitch', 'normal'):
        g = res[name]['gt']
        L += ['', f'## Game thread, {name} frames ({g["frameMs"]:.1f} ms each): runs {f2(g["runMs"])} ms', '',
              '- waits by reason: ' + ', '.join(f'{k} {f2(v)}' for k, v in g['waitByReason'].items()),
              '- waits by readier: ' + ', '.join(f'{k} {f2(v)}' for k, v in g['waitByReadier'].items()),
              '- inclusive (samples/frame): ' + '; '.join(f'{k} {v:.1f}' for k, v in res[name]['gtFunctions'][:20]),
              '- other game threads, inclusive (samples/frame, 1/8 sampled outside hitches): ' +
              '; '.join(f'{k} {v:.1f}' for k, v in res[name]['otherFunctions'][:20]),
              f'- I/O per frame: {json.dumps(res[name]["io"])}']
    L += ['', '## Worst hitches', '']
    for i, d in enumerate(res['worst']):
        L += [f'### {i + 1}. {d["interval"]:.1f} ms (median {d["median"]:.1f}) in {d["window"]} at {d["atSeconds"]:.1f} s',
              f'profiler: GT frame {d["game"]:.1f}, render CPU {d["renderCpu"]:.1f}, render path {d["renderSpan"]:.1f}, '
              f'GPU {d["gpu"]:.1f}; game thread ran {d["gtRunMs"]:.1f} ms; {d["coresBusy"]:.1f} cores busy',
              '- threads: ' + ', '.join(f'{n} {t:.1f}' for t, n in d['threads']),
              '- other processes: ' + ', '.join(f'{n} {t:.1f}' for t, n in d['otherProcesses']),
              f'- disk: game {d["disk"]["reads"]} reads {d["disk"]["MB"]:.1f} MB, all {d["disk"]["allMB"]:.1f} MB; '
              f'hard faults {d["faults"]}; files ' + json.dumps({k: round(v, 2) for k, v in d['files'].items()})]
        for wt in d['gtWaits']:
            L.append(f'- GT waited {wt["ms"]:.1f} ms ({wt["inFrameMs"]:.1f} in the frame, {wt["reason"]}), readied by '
                     f'{wt["readier"]}' + (f', {wt["readyToRunMs"]:.2f} ms to run' if wt['readyToRunMs'] is not None else ''))
            L.append(f'  - on: {" < ".join(wt["waitStack"])}')
            if wt['readyStack'] or wt['readyKernel']:
                L.append(f'  - readied from: {" < ".join(wt["readyStack"])} {" ".join(wt["readyKernel"])}')
        for wt in d['otherWaits']:
            L.append(f'- {wt["thread"]} waited {wt["ms"]:.1f} ms ({wt["inFrameMs"]:.1f} in the frame, {wt["reason"]}), '
                     f'readied by {wt["readier"]}')
            L.append(f'  - on: {" < ".join(wt["waitStack"])}')
            if wt['readyStack'] or wt['readyKernel']:
                L.append(f'  - readied from: {" < ".join(wt["readyStack"])} {" ".join(wt["readyKernel"])}')
        if d['gtFunctions']:
            L.append('- GT samples: ' + '; '.join(f'{k} {v}' for k, v in d['gtFunctions']))
        if d['otherFunctions']:
            L.append('- other threads\' samples: ' + '; '.join(f'{k} {v}' for k, v in d['otherFunctions']))
        L.append('')
    return '\n'.join(L)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('run')
    p.add_argument('--top', type=int, default=8)
    p.add_argument('--keep-etl', action='store_true')
    p.add_argument('--no-kernel-symbols', dest='kernel', action='store_false',
                   help='kernel frames by module only (no PDBs from Microsoft\'s symbol server)')
    a = p.parse_args()
    _, md = analyse(a.run, a.top, a.keep_etl, a.kernel)
    print(md)


if __name__ == '__main__':
    main()
