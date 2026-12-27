"""within_frame.py -- mode 7 with its errors allowed against the engine, in one frame and with one camera: within_frame.py
--out FILE (session.py launch first).

quality.py holds frames of two moments against each other, and what blinks or moves in the scene comes between them: the
engine fails its own limits there. Here the proof (groups/proof.rs) draws the depth of a span's packets twice within the
frame, by the engine's own draws and by the groups, into two depth targets of the port's own, and both are written to files.
The world goes on, the jitter too. Every pair is held to the limits of quality.py, which are not changed (vg_quality.cpp):
outlines at p99 within 0.5 px and none more than 1 px off, disparity at p99 within 0.5 px, no hole, no pixel of anything
thin lost; and nothing is left out for being near.

Situations: 8 views at rest; the head turning all the time; the first frames after mode 0, after no error was allowed, and
with the player put from place to place. Controls: errors of 16 px have to be refused in 6 views of 8 or more; an eye moved
by 1 and by 2 pixels, a wire taken out and a hole made in the groups' picture, each in every view.

--districts: other places, where more is made coarser: 14 districts, four directions each, are looked at first, and the 8
views with the most clusters coarser than the chunk (the GPU's own count) are taken, before anything is compared. There some
depths have to be others than the engine's: without that it would not be shown that anything coarser was compared at all.

Only depth is compared, so nothing is said here of normals and motion vectors. Exit code 1: any of it did not hold."""
import argparse
import json
import subprocess
import sys
import threading
import time

import prove_groups
import quality
import session

PAIRS = 1 << 17
FAULTS = 'eye:1', 'eye:2', 'wire', 'hole'
MASKED_NOTHING = '--all'


def pairs():
    out = {}
    for p in session.vr_bench.PLUGIN_LOG.glob('vg_pictures_*_*.bin'):
        _, _, frame, whose = p.stem.split('_')
        out.setdefault(int(frame), {})[whose] = p
    return [(f, v['engine'], v['groups']) for f, v in sorted(out.items()) if len(v) == 2]


def compare(engine, groups, fault=None):
    r = subprocess.run([quality.TOOL, 'compare', str(engine), str(groups), MASKED_NOTHING, *(['--fault', fault] if fault else [])], capture_output=True, text=True)
    if r.returncode not in (0, 1):
        raise SystemExit(f'vg_quality: {r.stderr.strip()}')
    return json.loads(r.stdout)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--out', required=True)
    p.add_argument('--px', type=int, default=50)
    p.add_argument('--trees', type=int, default=31)
    p.add_argument('--least', type=int, default=500)
    p.add_argument('--districts', action='store_true')
    a = p.parse_args()
    g, s = session.game(), session.sim()
    names = 'Mode', 'GroupTrees', 'GroupTreeLeast', 'ErrorPx'
    was = {n: g.u32(session.full('VirtualGeometry' + n)) for n in names}
    rows = []

    def put(**v):
        for n, x in v.items():
            g.set32(session.full('VirtualGeometry' + n), x)

    def clear():
        for f in session.vr_bench.PLUGIN_LOG.glob('vg_pictures_*.bin'):
            f.unlink()

    def say(row):
        rows.append(row)
        with open(a.out, 'a', encoding='utf-8') as f:
            f.write(json.dumps(row) + '\n')

    def take(n, do=None, faults=False, **more):
        """The pairs of the next n frames that have one, each of them compared."""
        clear()
        g.set32(quality.STAGE, 3 | PAIRS)
        g.set32(prove_groups.STAGE, 3)
        g.set32(quality.WANT, n)
        g.set32(prove_groups.PROOF, n)
        if do:
            do()
        end = time.monotonic() + 60
        while g.u32(quality.WANT) and time.monotonic() < end:
            time.sleep(.02)
        g.set32(prove_groups.PROOF, 0)
        g.set32(quality.WANT, 0)
        seen, size = -1, 0
        while seen != size:
            seen = size
            time.sleep(.7)
            size = sum(f.stat().st_size for f in session.vr_bench.PLUGIN_LOG.glob('vg_pictures_*.bin'))
        got = pairs()
        for i, (frame, engine, groups) in enumerate(got):
            r = compare(engine, groups)
            say(dict(more, n=i + 1, frame=frame, fault='', px=g.u32(session.full('VirtualGeometryErrorPx')) if do is None else None, pair=r))
            for fault in FAULTS if faults and i == 0 else ():
                say(dict(more, n=i + 1, frame=frame, fault=fault, pair=compare(engine, groups, fault)))
        clear()
        mine = [x for x in rows if x['what'] == more['what'] and x.get('view') == more.get('view') and not x['fault']]
        e = [e for x in mine for e in x['pair']['eyes']]
        print(more['what'], more.get('view', ''), f"{len(got)} pairs, {sum(x['pair']['holds'] for x in mine)} of {len(mine)} hold; at the worst: outline p99 {max((x['outline']['p99'] for x in e), default=None)} max {max((x['outline']['max'] for x in e), default=None)}, "
              f"disparity p99 {max((x['disparity']['p99'] for x in e), default=None)}, holes {max((x['holes'] for x in e), default=None)}, thin lost {max((x['thin']['lost'] for x in e), default=None)}, depths unlike up to {max((x['depths_unlike'] for x in e), default=None)}", flush=True)

    def turning(n, **more):
        over = threading.Event()
        t = threading.Thread(target=prove_groups.turn, args=(over,))
        t.start()
        try:
            time.sleep(1)
            take(n, **more)
        finally:
            over.set()
            t.join()
    try:
        put(GroupTrees=a.trees, GroupTreeLeast=a.least, ErrorPx=a.px, Mode=7)
        time.sleep(20)
        views, at = [(None, *v) for v in quality.VIEWS], None
        if a.districts:
            import tour
            tour.devgame.cmd('god')
            found = []
            for place, xyz in tour.PLACES.items():
                tour.land(xyz)
                time.sleep(12)
                for yaw in (0, 90, 180, 270):
                    s.head(yaw=float(yaw), pitch=-8., roll=0., pos=(0., 1.7, 0.))
                    time.sleep(2.5)
                    found.append((round(session.cuts(g, 1)['clusters_coarser'], 1), place, yaw))
            say(dict(what='survey', fault='', coarser=found))
            best = sorted(found, reverse=True)[:8]
            print('the views with the most coarser clusters:', best, flush=True)
            views = [(place, yaw, -8) for _, place, yaw in sorted(best, key=lambda x: x[1:])]
        for place, yaw, pitch in views:
            view = f'{yaw},{pitch}' if place is None else f'{place},{yaw}'
            if place != at:
                at = place
                tour.land(tour.PLACES[place])
                time.sleep(15)
            s.head(yaw=float(yaw), pitch=float(pitch), roll=0., pos=(0., 1.7, 0.))
            time.sleep(4)
            c = session.cuts(g, 1)
            say(dict(what='cuts', view=view, fault='', cuts={k: round(v, 1) for k, v in c.items()}))
            take(6, faults=True, what='at rest', view=view)
            put(ErrorPx=1600)
            time.sleep(1.5)
            take(2, what='errors of 16 px', view=view)
            put(ErrorPx=0)
            time.sleep(1.5)
            take(12, lambda: (time.sleep(.1), put(ErrorPx=a.px)), what='0 px to the allowed', view=view)
            put(Mode=0)
            time.sleep(1.5)
            take(6, lambda: put(Mode=7), what='mode 0 to 7', view=view)
        for _ in range(3):
            turning(20, what='turning')
        if not a.districts:
            over = threading.Event()
            t = threading.Thread(target=prove_groups.jump, args=(over,))
            t.start()
            try:
                for _ in range(3):
                    time.sleep(2)
                    take(20, what='put from place to place')
            finally:
                over.set()
                t.join()
    finally:
        g.set32(prove_groups.PROOF, 0)
        g.set32(prove_groups.STAGE, 0xFFFFFFFF)
        g.set32(quality.WANT, 0)
        g.set32(quality.STAGE, 6)
        put(**was)
        clear()
    ok, said = verdict(rows)
    print(*said, sep='\n')
    sys.exit(0 if ok else 1)


def holds(r):
    """The limits again, by the numbers (normals are not in it: -1)."""
    return r['cameras_apart'] == 0 and r['modes'] == [0, 7] and all(e['outline']['pixels'] > 1000 and e['outline']['p99'] <= .5 and e['outline']['max'] <= 1 and e['disparity']['pixels'] > 10_000 and e['disparity']['p99'] <= .5
                                                                    and e['holes'] == 0 and e['thin']['pixels'] > 0 and e['thin']['lost'] == 0 for e in r['eyes'])


def verdict(rows):
    """(deliver_v2.py asks this again of the file.)"""
    said, ok = [], True
    shown = [r for r in rows if 'pair' in r and not r['fault'] and r['what'] != 'errors of 16 px']
    districts = any(r['what'] == 'survey' for r in rows)
    least = {'at rest': 40, '0 px to the allowed': 80, 'mode 0 to 7': 40, 'turning': 50} | ({} if districts else {'put from place to place': 30})
    for what, n in least.items():
        mine = [r for r in shown if r['what'] == what]
        good = sum(holds(r['pair']) for r in mine)
        eyes = [e for r in mine for e in r['pair']['eyes']]
        ok &= len(mine) >= n and good == len(mine)
        far = lambda *k: max((e[k[0]][k[1]] if len(k) > 1 else e[k[0]] for e in eyes), default=None)  # noqa: B023, E731
        said.append(f"{what}: {good} of {len(mine)} pairs hold; at the worst: outline p99 {far('outline', 'p99')} px, farthest {far('outline', 'max')} px, disparity p99 {far('disparity', 'p99')} px, holes {far('holes')}, thin lost {far('thin', 'lost')}; depths that are not the same in up to {far('depths_unlike')} pixels of an eye")
    coarse = {}
    for r in rows:
        if r['what'] == 'errors of 16 px':
            coarse.setdefault(r['view'], []).append(holds(r['pair']))
    refused = sum(not all(v) for v in coarse.values())
    ok &= len(coarse) == 8 and refused >= 6
    faults = [(r['fault'], holds(r['pair'])) for r in rows if r['fault']]
    ok &= all(sum(f == n for f, _ in faults) >= 8 for n in FAULTS) and not any(h for _, h in faults)
    cuts = [r['cuts'] for r in rows if 'cuts' in r]
    ok &= len(cuts) == 8 and sum(c['clusters_coarser'] for c in cuts) > 0 and sum(c['clusters_hidden'] for c in cuts) > 0
    # that something coarser was compared: asked where the most of it is drawn, before the comparison was made
    others = sum(any(e['depths_unlike'] > 0 for e in r['pair']['eyes']) for r in shown)
    ok &= others > 0 or not districts
    said.append(f"depths that are not the engine's: in {others} of {len(shown)} pairs" + ('' if districts or others else ': every pair is the engine\'s to the bit, and whether anything coarser was in it has to be shown elsewhere (--districts)'))
    said.append(f"errors of 16 px are refused in {refused} of {len(coarse)} views; faults refused: {', '.join(f'{n} {sum(f == n and not h for f, h in faults)} of {sum(f == n for f, _ in faults)}' for n in FAULTS)}; coarser clusters a frame {sum(c['clusters_coarser'] for c in cuts) / max(1, len(cuts)):.0f}, hidden {sum(c['clusters_hidden'] for c in cuts) / max(1, len(cuts)):.0f}")
    said.append('IT HOLDS' if ok else 'IT DOES NOT HOLD')
    return ok, said


if __name__ == '__main__':
    main()
