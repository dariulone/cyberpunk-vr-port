"""switch_ab.py -- what a switch of the running game's comes to in the time between two frames (session.py launch first;
VG_EYE=640x640 before it, so that a frame waits for the processor and not for the graphics card).

    py -3.13 -B tools/virtual_geometry/switch_ab.py CyberpunkVR_KnownMonitors=0 CyberpunkVR_KnownMonitors=1 [--rounds 12]

The ways (NAME=VALUE, several joined by +) one after another, the first one twice, every other round backwards, a second after
each switch left out. Of each: the time between two frames (middle, mean, 99th percentile) and how much less than the first
way's of the same round, with the 95 % interval of a bootstrap over the rounds; `again` is the first way once more: how far it
is from itself is what cannot be told apart."""
import argparse
import json
import random
import statistics
import sys
import time

import session

sys.path[:0] = [str(session.ROOT / 'tools/vr_bench')]
import hitch_bench  # noqa: E402


def interval(d, seed=251, n=4000):
    r = random.Random(seed)
    m = sorted(statistics.median(r.choices(d, k=len(d))) for _ in range(n))
    return m[int(.025 * n)], m[int(.975 * n)]


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('ways', nargs='+')
    p.add_argument('--rounds', type=int, default=12)
    p.add_argument('--seconds', type=float, default=3)
    p.add_argument('--out')
    a = p.parse_args()
    g = session.game()
    sets = {w: [(n, int(v, 0)) for n, v in (one.split('=') for one in w.split('+'))] for w in a.ways}
    ways = [(a.ways[0], a.ways[0]), ('again', a.ways[0])] + [(w, w) for w in a.ways[1:]]
    was, rows = {n: g.u32(n) for s in sets.values() for n, _ in s}, []
    try:
        for n in range(a.rounds):
            for name, way in ways[::1 - n % 2 * 2]:
                for switch, value in sets[way]:
                    g.set32(switch, value)
                time.sleep(1)
                first = g.u64('CyberpunkVR_FrameProfileCount')
                time.sleep(a.seconds)
                t = sorted(r['interval'] for r in hitch_bench.profile_records(g, first, g.u64('CyberpunkVR_FrameProfileCount')))
                rows.append(dict(round=n, way=name, frames=len(t), median=statistics.median(t), mean=statistics.fmean(t), p99=t[int(.99 * len(t))]))
    finally:
        for switch, value in was.items():
            g.set32(switch, value)
    of = lambda way, k: [r[k] for r in rows if r['way'] == way]  # noqa: E731
    print(f'{"":46}{"frame, ms":>10}{"mean":>8}{"p99":>8}   less than the first: median [95 %], mean [95 %]')
    for name, _ in ways:
        out = f'{name:46}{statistics.median(of(name, "median")):10.3f}{statistics.median(of(name, "mean")):8.3f}{statistics.median(of(name, "p99")):8.2f}   '
        for k in ('median', 'mean'):
            d = [p - q for p, q in zip(of(ways[0][0], k), of(name, k))]
            out += '%+.3f [%+.3f %+.3f]  ' % (statistics.median(d), *interval(d))
        print(out)
    if a.out:
        with open(a.out, 'w', encoding='utf-8') as f:
            json.dump(rows, f, indent=0)


if __name__ == '__main__':
    main()
