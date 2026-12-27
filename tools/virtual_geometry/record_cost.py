"""record_cost.py -- what the scene's packets cost the processor to record, in the running game (session.py launch first).

    py -3.13 -B tools/virtual_geometry/record_cost.py [--rounds 6] [--seconds 4] [--ways stock,late,groups] [--out FILE]

Three ways of the same DLL and the same frame, one after another, `rounds` times, every other round backwards: the engine's
own draws (mode 0); every draw prepared by the engine and only replaced by a command of ours (mode 7, groups of one); and
groups (mode 7). (Others can be asked for: groups of at least 2, 3 or 8 draws, and trees: large chunks by their clusters.)
For each: the time of the recording threads in sub_1434EF0C0 and what stands in its place, by stage, the
draws the command lists got, and what the submission's thread spends before it; the median of the rounds, and all of them in
the file. The mode is switched and the first second after it is left out; nothing else is."""
import argparse
import json
import statistics
import struct
import time

import session

ALL = {'stock': dict(Mode=0), 'late': dict(Mode=7, GroupLeast=1, GroupTrees=0), 'groups': dict(Mode=7, GroupLeast=4, GroupTrees=0),
       'groups2': dict(Mode=7, GroupLeast=2, GroupTrees=0), 'groups3': dict(Mode=7, GroupLeast=3, GroupTrees=0), 'groups8': dict(Mode=7, GroupLeast=8, GroupTrees=0),
       'trees': dict(Mode=7, GroupLeast=4, GroupTrees=7), 'm6x1': dict(Mode=6), 'm6x2': dict(Mode=6, Detail=200), 'm6x4': dict(Mode=6, Detail=400),
       'm7x2': dict(Mode=7, Detail=200, GroupLeast=4, GroupTrees=0), 'm7x4': dict(Mode=7, Detail=400, GroupLeast=4, GroupTrees=0)}
ALL = {name: {'Detail': 100, **way} for name, way in ALL.items()}


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--rounds', type=int, default=6)
    p.add_argument('--seconds', type=float, default=4)
    p.add_argument('--ways', default='stock,late,groups')
    p.add_argument('--out')
    a = p.parse_args()
    ways = {w: ALL[w] for w in a.ways.split(',')}
    g = session.game()
    set_ = lambda n, v: g.set32(session.full('VirtualGeometry' + n), v)  # noqa: E731
    at, words = g.addr('CyberpunkVR_VirtualGeometryGroupCost'), 64 * 3 + 1
    # the processor's cycles a second: over a known time
    set_('GroupTime', 1)
    was = g.u32(session.full('VirtualGeometryMode'))
    rows = []

    def read():
        return struct.unpack(f'<{words}Q', g.read(at, words * 8)), g.u64('CyberpunkVR_PresentTiming', 0), time.perf_counter()
    try:
        for n in range(a.rounds):
            for way in list(ways)[::1 - n % 2 * 2]:
                for name, v in ways[way].items():
                    set_(name, v)
                time.sleep(4 if n == 0 else 1)  # (the first time the pipelines are made)
                x, f0, t0 = read()
                time.sleep(a.seconds)
                y, f1, t1 = read()
                d = [v - u for u, v in zip(x, y)]
                rows.append(dict(round=n, way=way, frames=f1 - f0, seconds=round(t1 - t0, 3), stages={s: d[3 * s:3 * s + 3] for s in range(64) if d[3 * s]}, submit=d[-1]))
    finally:
        set_('GroupTime', 0)
        set_('Mode', was)
        set_('GroupLeast', 4)
        set_('GroupTrees', 0)
        set_('Detail', 100)
    ghz = session.vr_bench.tsc_ghz() if hasattr(session.vr_bench, 'tsc_ghz') else tsc()
    if a.out:
        with open(a.out, 'a', encoding='utf-8') as f:
            f.writelines(json.dumps(dict(r, ghz=ghz)) + '\n' for r in rows)
    stages = sorted({s for r in rows for s in r['stages']})
    med = lambda way, f: statistics.median(f(r) for r in rows if r['way'] == way)  # noqa: E731
    print(f'milliseconds of the recording threads a frame (and draws a frame), medians of {a.rounds} rounds of {a.seconds} s; {ghz:.3f} GHz')
    print('stage ' + ''.join(f'{w:>22}' for w in ways))
    for s in stages + ['all', 'submit']:
        line = f'{s!s:6}'
        for way in ways:
            ms = lambda r: (sum(v[0] for v in r['stages'].values()) if s == 'all' else r['submit'] if s == 'submit' else r['stages'].get(s, (0, 0, 0))[0]) / r['frames'] / ghz / 1e6  # noqa: E731
            draws = lambda r: 0 if s == 'submit' else (sum(v[2] for v in r['stages'].values()) if s == 'all' else r['stages'].get(s, (0, 0, 0))[2]) / r['frames']  # noqa: E731
            line += f'{med(way, ms):12.3f} {med(way, draws):8.0f} '
        print(line)
    for way in ways:
        v = [sum(x[0] for x in r['stages'].values()) / r['frames'] / ghz / 1e6 for r in rows if r['way'] == way]
        print(f'  {way}: rounds {[round(x, 3) for x in v]}')


def tsc():
    """The time stamp counter's rate: the processor's base clock (Windows' own number, in MHz)."""
    import winreg
    with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r'HARDWARE\DESCRIPTION\System\CentralProcessor\0') as k:
        return winreg.QueryValueEx(k, '~MHz')[0] / 1000


if __name__ == '__main__':
    main()
