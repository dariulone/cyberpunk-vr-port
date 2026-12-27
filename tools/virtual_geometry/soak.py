"""soak.py -- one mode for a long time with the head always moving, in the running game (session.py launch first).

    py -3.13 -B tools/virtual_geometry/soak.py --name 7 --set Mode=7 GroupTrees=7 [--minutes 30] [--out FILE]
    ... --name toggles --swing Mode=0,6,7 --every 7      an export taken through these values, one every so many seconds

The head turns 60 degrees to either side at 30 degrees a second, nods, and walks a third of a metre about. Every ten seconds
a line goes to the file: frames shown, the longest time without one, the game's memory, the card's memory, clocks and
temperature, what mode 7 counted. Exit code 1: the game died, stood still for two seconds, or a counter of failures moved.
The last line is the summary, with what the memory grew by from the end of the fifth minute on."""
import argparse
import ctypes
import ctypes.wintypes as w
import json
import math
import subprocess
import sys
import time

import session


class Memory(ctypes.Structure):
    _fields_ = [('size', w.DWORD), ('faults', w.DWORD)] + [(n, ctypes.c_size_t) for n in ('peak_set', 'set', 'peak_paged', 'paged', 'peak_non', 'non', 'pagefile', 'peak_pagefile', 'private')]


K, P = ctypes.WinDLL('kernel32'), ctypes.WinDLL('psapi')
K.OpenProcess.restype = w.HANDLE
P.GetProcessMemoryInfo.argtypes = w.HANDLE, ctypes.POINTER(Memory), w.DWORD


def private_mb(handle):
    m = Memory(size=ctypes.sizeof(Memory))
    return round(m.private / 2**20) if P.GetProcessMemoryInfo(handle, m, m.size) else None


def card():
    out = subprocess.run(['nvidia-smi', '--query-gpu=memory.used,clocks.gr,clocks.mem,temperature.gpu,power.draw', '--format=csv,noheader,nounits'],
                         capture_output=True, text=True, creationflags=0x08000000).stdout.split(',')
    return dict(zip(('card_mb', 'core_mhz', 'memory_mhz', 'celsius', 'watts'), (float(v) for v in out))) if len(out) == 5 else {}


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--name', required=True)
    p.add_argument('--set', nargs='*', default=[], help='VirtualGeometry exports without that prefix, Name=Value')
    p.add_argument('--minutes', type=float, default=30)
    p.add_argument('--out')
    p.add_argument('--swing')
    p.add_argument('--every', type=float, default=7)
    a = p.parse_args()
    g, head = session.game(), session.sim()
    handle = K.OpenProcess(0x1000 | 0x0010, False, session.pid())
    kept = {}
    for item in a.set:
        n, v = item.split('=')
        kept[n] = g.u32(session.full('VirtualGeometry' + n))
        g.set32(session.full('VirtualGeometry' + n), int(v, 0))
    swung, values = (a.swing.split('=')[0], [int(v, 0) for v in a.swing.split('=')[1].split(',')]) if a.swing else (None, [])
    if swung:
        kept[swung] = g.u32(session.full('VirtualGeometry' + swung))
    turn = -1
    frames = lambda: g.u64('CyberpunkVR_PresentTiming', 0)  # noqa: E731
    failures = lambda: [g.u64('CyberpunkVR_VirtualGeometryGroupStats', i) for i in (10, 11, 17)]  # noqa: E731 lists, signals, stale draws
    begin = last_line = last_new = time.monotonic()
    first = seen = frames()
    base, rows, why, longest, worst = failures(), [], None, 0., 0.

    def line(**more):
        rows.append(dict(name=a.name, at=time.strftime('%H:%M:%S'), seconds=round(time.monotonic() - begin, 1), frames=seen - first, longest_still_ms=round(longest * 1000),
                         private_mb=private_mb(handle), failures=[y - x for x, y in zip(base, failures())], **card(), **more))
        if a.out:
            with open(a.out, 'a', encoding='utf-8') as f:
                f.write(json.dumps(rows[-1]) + '\n')
    try:
        while time.monotonic() - begin < a.minutes * 60:
            time.sleep(.01)
            t = time.monotonic() - begin
            if swung and int(t / a.every) != turn:
                turn = int(t / a.every)
                g.set32(session.full('VirtualGeometry' + swung), values[turn % len(values)])
            head.head(yaw=60 - abs(t * 30 % 240 - 120), pitch=12 * math.sin(t / 3), roll=0., pos=(.3 * math.sin(t / 5), 1.7, .3 * math.cos(t / 7) - .3))
            n, now = frames(), time.monotonic()
            if n != seen:
                seen, last_new = n, now
            longest = max(longest, now - last_new)
            if now - last_new > 2:
                why = 'no new frame for two seconds'
                break
            if now - last_line > 10:
                line()
                worst, longest, last_line = max(worst, longest), 0., now
    except (OSError, RuntimeError) as e:
        why = f'{type(e).__name__}: {e}'
    if why:
        time.sleep(15)
    warm = [r for r in rows if r['seconds'] > min(300, a.minutes * 15)]
    grown = {k: warm[-1][k] - warm[0][k] for k in ('private_mb', 'card_mb') if len(warm) > 1 and None not in (warm[-1].get(k), warm[0].get(k))}
    lost = rows[-1]['failures'] if rows else None
    summary = dict(name=a.name, summary=True, set=a.set, swing=a.swing, turns=turn + 1, seconds=round(time.monotonic() - begin), frames=seen - first, why=why, grown=grown, failures=lost, longest_still_ms=round(max(worst, longest) * 1000))
    if a.out:
        with open(a.out, 'a', encoding='utf-8') as f:
            f.write(json.dumps(summary) + '\n')
    print(json.dumps(summary))
    if not why:
        for n, v in kept.items():
            g.set32(session.full('VirtualGeometry' + n), v)
        head.head(yaw=0., pitch=0., roll=0., pos=(0., 1.7, 0.))
    sys.exit(1 if why or any(lost or [1]) else 0)


if __name__ == '__main__':
    main()
