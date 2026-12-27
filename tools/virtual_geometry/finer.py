"""finer.py -- does mode 6 bring the picture nearer to the finest meshes the game has? finer.py --out FILE (session.py launch
first).

The reference is the game's own finest level of every object, as far as it has one loaded: mode 6 with its distances x8, no
chains, nothing left out. Against it, with the world, the head and the jitter held still: the game as it is (mode 0, twice),
mode 6 x2 and x4, and as the control x1 with the port's chains, which only make simpler what the game was drawing already.
What is compared are the engine's own depth targets of both eyes (vg_quality.cpp): how many pixels of outlines are more than
a pixel from the reference's, how many depths are others. Nearer is only what is nearer in the sum of all views, in more
views than not, and by more than the game differs from itself; the control must not be. Exit code 1: it is not so."""
import argparse
import json
import sys
import time

import quality
import session
from compare_views import freeze

WAYS = {'game': dict(Mode=0), 'x2': dict(Mode=6, Detail=200, ErrorPx=0, LodCull=0), 'x4': dict(Mode=6, Detail=400, ErrorPx=0, LodCull=0),
        'x1, chains': dict(Mode=6, Detail=100, ErrorPx=200, LodCull=0), 'game again': dict(Mode=0), 'the finest again': dict(Mode=6, Detail=800, ErrorPx=0, LodCull=0)}


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--out', required=True)
    p.add_argument('--views', type=int, default=len(quality.VIEWS))
    a = p.parse_args()
    g, s = session.game(), session.sim()
    names = 'Mode', 'Detail', 'ErrorPx', 'LodCull'
    was = {n: g.u32(session.full('VirtualGeometry' + n)) for n in names}
    folder = session.OUT / 'pictures'
    folder.mkdir(parents=True, exist_ok=True)
    rows = []

    def put(v):
        for n in [k for k in v if k != 'Mode'] + ['Mode']:
            g.set32(session.full('VirtualGeometry' + n), v[n])

    def picture(name):
        for _ in range(8):
            got = quality.take(g, 2)
            if len(got) == 2 and got[0]['clip'] == got[1]['clip']:
                to = folder / f'finer-{name}.bin'
                got[1]['path'].replace(to)
                return dict(got[1], path=to)
            time.sleep(1)
        raise SystemExit('no picture of a head at rest')
    try:
        g.set32(quality.STAGE, 6 | quality.STILL)
        for yaw, pitch in quality.VIEWS[:a.views]:
            s.head(yaw=float(yaw), pitch=float(pitch), roll=0., pos=(0., 1.7, 0.))
            put(WAYS['the finest again'])
            time.sleep(12)  # (the finer meshes and their numbers are asked for and come)
            freeze(True)
            time.sleep(2)
            reference = picture('reference')
            pictures = {}
            for n, (name, v) in enumerate(WAYS.items()):
                put(v)
                time.sleep(5)
                pictures[name] = picture(n)
            freeze(False)
            for name, r in zip(pictures, quality.compare([reference], list(pictures.values()))):
                far = sum(e['outline']['beyond_1'] for e in r['eyes'])
                row = dict(view=f'{yaw},{pitch}', way=name, cameras_apart=r['cameras_apart'], outline_pixels_off=far, outline_pixels=sum(e['outline']['pixels'] for e in r['eyes']), depths_other=sum(e['depths_unlike'] for e in r['eyes']),
                           disparity_beyond_half=sum(e['disparity']['beyond_half'] for e in r['eyes']), by_eye=[e['outline']['beyond_1'] for e in r['eyes']])
                rows.append(row)
                print(json.dumps(row), flush=True)
                with open(a.out, 'a', encoding='utf-8') as f:
                    f.write(json.dumps(row) + '\n')
            for h in (reference, *pictures.values()):
                h['path'].unlink(missing_ok=True)
    finally:
        freeze(False)
        g.set32(quality.WANT, 0)
        g.set32(quality.STAGE, 6)
        put({n: was[n] for n in names})
        s.head(yaw=0., pitch=0., roll=0., pos=(0., 1.7, 0.))
    ok, said = verdict(rows)
    print(*said, sep='\n')
    sys.exit(0 if ok else 1)


def verdict(rows):
    """(deliver_v2.py asks this again of the file.)"""
    said, ok = [], all(r['cameras_apart'] == 0 for r in rows)
    of = lambda way, k: [r[k] for r in rows if r['way'] == way]  # noqa: E731
    for k in ('outline_pixels_off', 'depths_other'):
        game, again, finest = of('game', k), of('game again', k), of('the finest again', k)
        noise = max(abs(sum(game) - sum(again)), sum(finest))
        said.append(f"{k}: the game {sum(game)} (again {sum(again)}), the finest from itself {sum(finest)}")
        ok &= len(game) >= 8 and sum(game) > 0
        for way, nearer in (('x2', True), ('x4', True), ('x1, chains', False)):
            v = of(way, k)
            views = sum(x < y for x, y in zip(v, game))
            better = sum(game) - sum(v) > 2 * noise and 2 * views > len(v)
            ok &= better == nearer
            said.append(f"{k}: {way}: {sum(v)}, fewer in {views} of {len(v)} views: {'nearer to the finest' if better else 'not nearer'}")
    ok &= sum(of('x4', 'outline_pixels_off')) <= sum(of('x2', 'outline_pixels_off'))
    said.append('IT HOLDS' if ok else 'IT DOES NOT HOLD')
    return ok, said


if __name__ == '__main__':
    main()
