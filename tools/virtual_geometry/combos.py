"""combos.py -- mode 6 in the running game (session.py launch first): its four combinations for every multiplier.

    py -3.13 -B tools/virtual_geometry/combos.py [--times 1,2,4] [--seconds 4] [--out FILE]

For every multiplier the engine's LODs are moved by: the chains and the culling of skeletons on, one of them, the other, none
of them, and the engine alone (mode 0) before each. A line has what the counters of session.py `lod` say of a frame, and what
is asked of it. Exit code 1: with the chains no instance was reduced, without them one was, or the same of the culling."""
import argparse
import json
import sys
import time

import session

ASKED = 'Mode', 'Detail', 'ErrorPx', 'LodCull'


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--times', default='1,2,4')
    p.add_argument('--seconds', type=float, default=4)
    p.add_argument('--settle', type=float, default=15)
    p.add_argument('--out')
    a = p.parse_args()
    g = session.game()
    name = lambda n: session.full('VirtualGeometry' + n)  # noqa: E731
    was = {n: g.u32(name(n)) for n in ASKED}
    ok = True
    try:
        for times in map(int, a.times.split(',')):
            for chains, cull in ((None, None), (1, 1), (1, 0), (0, 1), (0, 0)):
                stock = chains is None
                # (0 px of error allowed: every level is the engine's own indices)
                values = dict(Mode=0) if stock else dict(Detail=times * 100, ErrorPx=50 if chains else 0, LodCull=cull, Mode=6)
                for n, v in values.items():
                    g.set32(name(n), v)
                time.sleep(4 if stock else a.settle)
                r = dict(times=times, chains=chains, cull=cull, **session.lod(g, a.seconds))
                good = stock or ((r['reduced'] > 0) == bool(chains) and (r['hidden'] > 0) == bool(cull))
                ok &= good
                print(json.dumps(dict(r, ok=good)), flush=True)
                if a.out:
                    with open(a.out, 'a', encoding='utf-8') as f:
                        f.write(json.dumps(dict(r, ok=good)) + '\n')
    finally:
        for n in ('Detail', 'ErrorPx', 'LodCull', 'Mode'):
            g.set32(name(n), was[n])
    sys.exit(0 if ok else 1)


if __name__ == '__main__':
    main()
