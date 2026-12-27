"""cpu_work.py -- the processor time the game's threads run for, a frame, in the running game (session.py launch first).

    py -3.13 -B tools/virtual_geometry/cpu_work.py [--ways stock,stock2,groups] [--rounds 8] [--seconds 6] [--out FILE]

"CPU work" of docs/virtual-geometry-v2 EVIDENCE.md: the sum of the time every thread was running, waits not counted, by the
scheduler's own count of each thread's cycles (QueryThreadCycleTime; reference cycles, whatever the clock). The ways are
taken one after another, every other round backwards, the first second after a switch left out. `stock2` is the same as
stock: what differs between the two is the measurement's noise. For each way: the median over the rounds of all threads, of
the render graph's workers and of the rest, by the threads' names; and against stock the median of the rounds' differences
with the 95 % interval of a bootstrap over the rounds.

The time between two frames is there, too. Where the graphics card is the slower one it says nothing of the processor;
--eye 480 of session.py launch makes the eyes' pictures so small that the processor's critical path is what it shows."""
import argparse
import collections
import ctypes
import ctypes.wintypes as w
import json
import random
import statistics
import time

import record_cost
import session

K = ctypes.WinDLL('kernel32', use_last_error=True)
K.OpenThread.restype = K.CreateToolhelp32Snapshot.restype = w.HANDLE
K.OpenThread.argtypes = w.DWORD, w.BOOL, w.DWORD
K.QueryThreadCycleTime.argtypes = w.HANDLE, ctypes.POINTER(ctypes.c_uint64)
K.CloseHandle.argtypes = w.HANDLE,
K.GetThreadDescription.argtypes = w.HANDLE, ctypes.POINTER(ctypes.c_wchar_p)
K.LocalFree.argtypes = ctypes.c_void_p,


class Entry(ctypes.Structure):
    _fields_ = [('size', w.DWORD), ('usage', w.DWORD), ('tid', w.DWORD), ('pid', w.DWORD), ('base', w.LONG), ('delta', w.LONG), ('flags', w.DWORD)]


K.Thread32First.argtypes = K.Thread32Next.argtypes = w.HANDLE, ctypes.POINTER(Entry)


class Threads:
    """The game's threads: kept open, so that one that ends keeps its count."""
    LIMITED = 0x0800

    def __init__(self, pid):
        self.pid, self.open = pid, {}
        self.look()

    def look(self):
        snap = K.CreateToolhelp32Snapshot(4, 0)
        e = Entry(size=ctypes.sizeof(Entry))
        more = K.Thread32First(snap, e)
        while more:
            if e.pid == self.pid and e.tid not in self.open:
                h = K.OpenThread(self.LIMITED, False, e.tid)
                if h:
                    name = ctypes.c_wchar_p()
                    K.GetThreadDescription(h, name)
                    self.open[e.tid] = h, name.value or '(no name)'
            more = K.Thread32Next(snap, e)
        K.CloseHandle(snap)

    def cycles(self):
        self.look()
        out, n = {}, ctypes.c_uint64()
        for tid, (h, name) in self.open.items():
            if K.QueryThreadCycleTime(h, n):
                out[tid] = n.value
        return out


def interval(d, seed=251, n=10000):
    r = random.Random(seed)
    m = sorted(statistics.median(r.choices(d, k=len(d))) for _ in range(n))
    return m[int(.025 * n)], m[int(.975 * n)]


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--ways', default='stock,stock2,groups')
    p.add_argument('--rounds', type=int, default=8)
    p.add_argument('--seconds', type=float, default=6)
    p.add_argument('--out')
    a = p.parse_args()
    g = session.game()
    ways = {n: record_cost.ALL['stock' if n == 'stock2' else n] for n in a.ways.split(',')}
    set_ = lambda n, v: g.set32(session.full('VirtualGeometry' + n), v)  # noqa: E731
    kept = {n: g.u32(session.full('VirtualGeometry' + n)) for n in ('Mode', 'GroupLeast', 'GroupTrees', 'Detail')}
    threads, ghz, rows = Threads(session.pid()), record_cost.tsc(), []
    frame = lambda: g.u64('CyberpunkVR_PresentTiming', 0)  # noqa: E731
    try:
        for n in range(a.rounds):
            for way in list(ways)[::1 - n % 2 * 2]:
                for name, v in ways[way].items():
                    set_(name, v)
                time.sleep(6 if n == 0 else 1.5)
                f0, t0, x = frame(), time.perf_counter(), threads.cycles()
                time.sleep(a.seconds)
                f1, t1, y = frame(), time.perf_counter(), threads.cycles()
                if f1 == f0:
                    raise SystemExit(f'round {n}, {way}: the game shows no more frames ({len(rows)} windows are in the file)')
                by = collections.Counter()
                for tid, c in y.items():
                    by[threads.open[tid][1]] += (c - x.get(tid, 0)) / (f1 - f0) / ghz / 1e6
                rows.append(dict(round=n, way=way, frames=f1 - f0, interval=round((t1 - t0) * 1000 / (f1 - f0), 4), threads={k: round(v, 4) for k, v in by.items() if v > .0005}))
                if a.out:  # (at once: the game may not live to the last)
                    with open(a.out, 'a', encoding='utf-8') as f:
                        f.write(json.dumps(dict(rows[-1], ghz=ghz)) + '\n')
    finally:
        for name, v in kept.items():
            set_(name, v)
    of = lambda way, names=None: [sum(v for k, v in r['threads'].items() if names is None or k in names) for r in sorted(rows, key=lambda r: r['round']) if r['way'] == way]  # noqa: E731
    base = list(ways)[0]
    names = sorted({k for r in rows for k in r['threads']}, key=lambda k: -statistics.median(of(base, {k})))
    print(f'milliseconds the threads ran for, a frame: medians of {a.rounds} rounds of {a.seconds} s; {ghz:.3f} GHz; frames a second '
          + ', '.join(f"{x} {statistics.median(r['frames'] for r in rows if r['way'] == x) / a.seconds:.2f}" for x in ways))
    print(f"{'':34}" + ''.join(f'{x:>12}' for x in ways))
    for label, which in [('all', None)] + [(k, {k}) for k in names[:14]]:
        print(f'{label:34}' + ''.join(f'{statistics.median(of(x, which)):12.3f}' for x in ways))
    between = lambda way: [r['interval'] for r in sorted(rows, key=lambda r: r['round']) if r['way'] == way]  # noqa: E731
    print(f"{'between two frames':34}" + ''.join(f'{statistics.median(between(x)):12.3f}' for x in ways))
    for x in list(ways)[1:]:
        d = [v - u for u, v in zip(between(base), between(x))]
        print(f'  {x} - {base} between two frames: {statistics.median(d):+.3f} ms, 95 % {interval(d)[0]:+.3f}..{interval(d)[1]:+.3f}')
        d = [v - u for u, v in zip(of(base), of(x))]
        print(f'  {x} - {base}: {statistics.median(d):+.3f} ms, 95 % {interval(d)[0]:+.3f}..{interval(d)[1]:+.3f}; rounds {[round(v, 2) for v in d]}')


if __name__ == '__main__':
    main()
