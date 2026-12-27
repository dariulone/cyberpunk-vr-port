"""The files modes 3 to 5 keep on the disk (cache/vg/*.cvg), over three launches of the game: cache_live.py --out FILE

1. cold: the folder is empty, all is built. How many wait for it is looked at all the time and must never be more than 64,
   while more than that are asked for; what waits is the engine's. (Built and not published: owned_modes.py --unpublished.)
2. warm: the same scene; what is there is read, not built, and no file is written over.
3. spoilt: a bit changed in a third of the files, a third cut short, the version of a third raised. What the scene asks for
   is built again, byte for byte the file it was, and every range has one owner all the while.
What the folder held before is set aside first and put back whatever happens (owned_modes.py)."""
import argparse
import hashlib
import json
import random
import sys
import time

import session  # noqa: F401  (puts vr_bench and the rest on the path)
import owned_modes
import run_acceptance as acc

MOST_WAITING = 64


def files():
    return {p.name: (hashlib.sha256(p.read_bytes()).hexdigest(), p.stat().st_mtime_ns) for p in acc.VG_CACHE_DIR.glob('*.cvg')}


def frames_of(g, seconds):
    f = acc.VG_TRACE_DIR / 'frames/exact.jsonl'
    f.unlink(missing_ok=True)
    g.set32('CyberpunkVR_VirtualGeometryTraceActive', 1)
    time.sleep(seconds)
    g.set32('CyberpunkVR_VirtualGeometryTraceActive', 0)
    time.sleep(1)
    r = [json.loads(x) for x in f.read_text(encoding='utf-8-sig').splitlines() if x.startswith('{')] if f.exists() else []
    return dict(frames=len(r), two_owners=sum(x['eligible'] != x['stock'] + x['executed'] + x['empty'] for x in r), **{k: sum(x[k] for x in r) for k in ('eligible', 'stock', 'executed', 'wrongOwner', 'lostEvents')})


def settle(g, least, most):
    """Until no more is built for 6 seconds; the most that waited at once."""
    begin, last, since, waiting, r = time.time(), None, time.time(), 0, {}
    while time.time() - begin < most and (time.time() - begin < least or time.time() - since < 6):
        r = acc.read_vg_report(g) or r
        waiting = max(waiting, r.get('coldQueue', 0))
        now = (r.get('diskHits'), r.get('freshBuilds'))
        if now != last:
            last, since = now, time.time()
        time.sleep(.05)
    return dict(waiting_at_most=waiting, disk_hits=r.get('diskHits', 0), built=r.get('freshBuilds', 0), resident=r.get('residentMeshes', 0))


def launch(a, name):
    session.launch(a.save)
    row = dict(launch=name)
    try:
        g = session.game()
        put = lambda n, v: g.set32('CyberpunkVR_VirtualGeometry' + n, v)  # noqa: E731
        try:
            session.sim().head(yaw=0., pitch=0., roll=0., pos=(0., 1.7, 0.))
            for n, v in (('CompatFlags', 1), ('TraceCase', acc.CASE_INDEX['exact']), ('TraceScene', 0), ('Mode', 3)):
                put(n, v)
            row['at_first'] = frames_of(g, 1.5)
            row |= settle(g, 25, a.seconds)
            row['window'] = frames_of(g, 4)
        finally:
            acc.reset_vg_controls(g)
            put('CompatFlags', 0)
    finally:
        session.close()
    return row


def spoil(names, rng):
    done = {}
    for i, n in enumerate(sorted(names)):
        p = acc.VG_CACHE_DIR / n
        b = bytearray(p.read_bytes())
        how = ('a bit', 'cut', 'version')[i % 3]
        if how == 'a bit':
            b[rng.randrange(len(b))] ^= 1 << rng.randrange(8)
        elif how == 'cut':
            del b[rng.randrange(len(b)):]
        else:
            b[4] += 1
        p.write_bytes(b)
        done[n] = how
    return done


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--out', type=session.Path, required=True)
    p.add_argument('--save', default='AutoSave-4')
    p.add_argument('--seconds', type=float, default=150, help='at most, for the building to come to rest')
    a = p.parse_args()
    if session.vr_bench.game_running():
        raise SystemExit('close the game first')
    owned_modes.keep()
    rows = []

    def say(row):
        rows.append(row)
        print(json.dumps(row), flush=True)
    try:
        for f in acc.VG_CACHE_DIR.glob('*.cvg'):  # (its copy is aside)
            f.unlink()
        cold = launch(a, 'cold')
        first = files()
        say(dict(cold, files=len(first)))
        warm = launch(a, 'warm')
        second = files()
        say(dict(warm, files=len(second), written_over=sum(second.get(n) != v for n, v in first.items())))
        how = spoil(second, random.Random(251))
        spoilt = files()
        third_row = launch(a, 'spoilt')
        third = files()
        again = [n for n in how if third.get(n) != spoilt[n]]
        say(dict(third_row, files=len(third), spoilt=len(how), made_again=len(again), made_again_the_same=sum(third[n][0] == second[n][0] for n in again if n in third),
                 made_again_by_how={k: sum(how[n] == k for n in again) for k in ('a bit', 'cut', 'version')}))
    finally:
        owned_modes.restore()
        with open(a.out, 'a', encoding='utf-8') as f:
            f.writelines(json.dumps(r) + '\n' for r in rows)
    c, w, s = rows
    one = lambda x: x['frames'] >= 60 and not (x['two_owners'] or x['wrongOwner'] or x['lostEvents'])  # noqa: E731
    ok = c['at_first']['stock'] > 0 and all(not (x['at_first'][k]) for x in rows for k in ('two_owners', 'wrongOwner', 'lostEvents')) and all(one(x['window']) and x['window']['executed'] > 0 and x['waiting_at_most'] <= MOST_WAITING for x in rows)
    ok &= c['disk_hits'] == 0 and c['built'] > MOST_WAITING and w['disk_hits'] > MOST_WAITING and w['written_over'] == 0
    ok &= s['made_again'] > 0 and s['made_again'] == s['made_again_the_same'] and min(s['made_again_by_how'].values()) > 0
    print('IT HOLDS' if ok else 'IT DOES NOT HOLD')
    sys.exit(0 if ok else 1)


if __name__ == '__main__':
    main()
