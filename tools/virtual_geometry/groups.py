"""groups.py -- which of the main view's draws are one but for the chunk, and what does change between them.

    py -3.13 -B tools/virtual_geometry/groups.py [--csv FILE] [--frames 3] [--least 4]

The flight recorder (CyberpunkVR_VirtualGeometryFlight 2) writes the last draws of the scene stages with everything they
were bound with to log/vg_flight_draws.csv; without --csv it is told to, in the running game, and the file is deleted. Best
in mode 0: a group of mode 7 is no draw to the recorder. A run is a row of draws, one after another in one command list,
whose packets name the same pipeline and material and nothing of the object's own (rust/.../groups/plan.rs `same_state`).
For every stage: the draws, those that are the engine's by nature, the runs, and the draws in runs of --least and more; and
what the engine bound anew within a run, which is what a group's commands have to carry. The last lines are the share the
groups have of all that is plain (the cohort: rigid meshes with nothing of the object's own, whatever becomes of them) and of
everything drawn, in draws and in triangles times instances; --out adds them to a file. --executed: then mode 7 is on for a while, and
the commands and triangles the GPU itself counted in the groups' draws are held against the same cohort. At the end, how many of the draws'
arguments do not follow from their packets: anything but 0 makes the groups wrong."""
import argparse
import collections
import csv
import json
import time

import session

OF_ITS_OWN, PERSISTENT = 15 << 13, 1 << 59
BATCHED, OWN_DATA = 1 << 51, 1 << 50


def rows(path):
    with open(path, encoding='utf-8') as f:
        for r in csv.DictReader(f):
            r['tables'] = r['tables'].split('|')[:36]
            r['vbs'] = r['vbs'].split('|')[:8]
            for k in ('draw', 'frame', 'stage', 'indices', 'plain', 'skinned', 'instances', 'first'):
                r[k] = int(r[k])
            for k in ('packet0', 'packet1', 'record0'):
                r[k] = int(r[k], 16)
            yield r


def plain(r):
    # (the chunk's record begins with its kind: 0 is a mesh, 2 a decal's box, which the engine gives constants of its own)
    return r['skinned'] == 0 and r['record0'] & 255 == 0 and r['packet0'] & OF_ITS_OWN == 0 and r['packet1'] & (BATCHED | OWN_DATA) == BATCHED


def state(r):
    return r['stage'], r['pso'], r['packet0'] >> 32, r['packet1'] >> 50


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--csv')
    p.add_argument('--frames', type=int, default=3)
    p.add_argument('--least', type=int, default=4)
    p.add_argument('--out')
    p.add_argument('--executed', action='store_true')
    p.add_argument('--windows', type=int, default=1, help='--executed: so many of them, one after the other')
    p.add_argument('--seconds', type=float, default=5, help='--executed: each')
    p.add_argument('--name', default='')
    a = p.parse_args()
    path = a.csv or session.vr_bench.PLUGIN_LOG / 'vg_flight_draws.csv'
    if not a.csv:
        path.unlink(missing_ok=True)
        session.game().set32('CyberpunkVR_VirtualGeometryFlight', 2)
        for _ in range(200):
            time.sleep(.1)
            if path.exists():
                break
        time.sleep(1.5)
    draws = sorted(rows(path), key=lambda r: r['draw'])
    if not a.csv:
        path.unlink()  # (50 MB)
    frames = sorted({r['frame'] for r in draws})[2:-2][-a.frames:]
    lists = collections.defaultdict(list)
    for r in draws:
        if r['frame'] in frames:
            lists[r['frame'], r['list']].append(r)
    n, wrong = len(frames), 0
    stages = collections.defaultdict(lambda: (collections.Counter(), collections.Counter()))
    for rs in lists.values():
        i = 0
        while i < len(rs):
            t, changes = stages[rs[i]['stage']]
            triangles = lambda run: sum(r['indices'] // 3 * r['instances'] for r in run)  # noqa: E731
            j = i + 1
            if not plain(rs[i]):
                t['draws'] += 1
                t["the engine's"] += 1
                t['all triangles'] += triangles(rs[i:j])
                i = j
                continue
            while j < len(rs) and plain(rs[j]) and state(rs[j]) == state(rs[i]):
                j += 1
            run = rs[i:j]
            i = j
            t['draws'] += len(run)
            t['runs'] += 1
            t['plain'] += len(run)
            t['plain triangles'] += triangles(run)
            t['all triangles'] += triangles(run)
            if len(run) >= a.least:
                t['groups'] += 1
                t['in groups'] += len(run)
                t['triangles'] += triangles(run)
            wrong += sum(r['packet0'] & PERSISTENT != 0 and (r['first'], r['instances']) != (r['packet1'] >> 33 & 0x1FFFF, r['packet1'] >> 18 & 0x7FFF) for r in run)
            for x, y in zip(run, run[1:]):
                changes.update(f'table {k}' for k in range(36) if x['tables'][k] != y['tables'][k])
                changes.update(f'vb{k}' for k in range(8) if x['vbs'][k] != y['vbs'][k])
                changes.update(['ib'] if x['ib'] != y['ib'] else [])
    names = 'draws', "the engine's", 'runs', 'groups', 'in groups', 'triangles', 'plain triangles', 'all triangles'
    print(f'{n} frames; a frame:\nstage ' + ''.join(f'{x:>17}' for x in names) + '   bound anew within a run')
    for k, (t, changes) in sorted(stages.items()):
        print(f'{k:5} ' + ''.join(f'{t[x] / n:17.0f}' for x in names) + f'   {dict(changes.most_common(9))}')
    print('  all ' + ''.join(f'{sum(t[x] for t, _ in stages.values()) / n:17.0f}' for x in names))
    for over, which in (('every stage', sorted(stages)), ('stages 3 and 6', [3, 6])):
        t = sum((stages[k][0] for k in which), collections.Counter())
        share = {f'{w} of {d}': round(t[x] / max(1, t[d]), 4) for w, x, d in (('draws', 'in groups', 'plain'), ('triangles', 'triangles', 'plain triangles'), ('draws', 'in groups', 'draws'), ('triangles', 'triangles', 'all triangles'))}
        print(f'{over}: {share}')
        if a.out:
            with open(a.out, 'a', encoding='utf-8') as f:
                f.write(json.dumps(dict(name=a.name, over=over, frames=n, least=a.least, **share, counts={k: round(v / n, 1) for k, v in t.items()})) + '\n')
    if a.executed:
        g = session.game()
        mode, trees = session.full('VirtualGeometryMode'), session.full('VirtualGeometryGroupTrees')
        was = g.u32(mode), g.u32(trees)
        g.set32(trees, 0)
        g.set32(mode, 7)
        time.sleep(15)

        def read():
            v = [g.u64('CyberpunkVR_VirtualGeometryGroupStats', i) for i in (16, 17, 20, 21)]
            return g.u64('CyberpunkVR_PresentTiming', 0), v[0], v[1], v[2] | v[3] << 32
        t = sum((c for c, _ in stages.values()), collections.Counter())
        try:
            for window in range(a.windows):
                x = read()
                time.sleep(a.seconds)
                d = [j - i for i, j in zip(x, read())]
                done = {'window': window, 'frames': d[0], 'commands a frame': round(d[1] / d[0], 1), 'stale': d[2], 'triangles a frame': round(d[3] / d[0]), 'draws of plain': round(d[1] / d[0] / (t['plain'] / n), 4),
                        'triangles of plain triangles': round(d[3] / d[0] / (t['plain triangles'] / n), 4)}
                print(f'executed by the GPU: {done}')
                if a.out:
                    with open(a.out, 'a', encoding='utf-8') as f:
                        f.write(json.dumps(dict(name=a.name, over='executed', **done)) + '\n')
        finally:
            g.set32(mode, was[0])
            g.set32(trees, was[1])
    print(f'arguments that do not follow from the packet: {wrong}')


if __name__ == '__main__':
    main()
