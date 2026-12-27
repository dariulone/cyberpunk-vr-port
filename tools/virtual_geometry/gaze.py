"""gaze.py -- where the eyes look and what mode 7 draws, the head held still and the world too: gaze.py --out FILE
(session.py launch first).

The looks are put in where the headset's own samples come in, on the OpenXR frame thread (cvr_xr::eye_gaze, its TEST_MODE),
and go the whole way from there: snapshot, age, the port's frame, the GPU's walk. No eye was tracked for this: there is no
headset with eye tracking here. A round: nobody knows where the eyes look; ahead, left, right; a jump from one side to the
other every 100 ms; a blink (the runtime says: no sample); left again, and then the tracker is stuck: the runtime gives the
same sample in every frame, valid and not new, so that it grows old: how long until it is not used any more is measured,
120 ms are allowed. Without a look every place has to get the
same tolerance: as many coarse clusters as before. (OpenXR has one ray for both eyes; an eye that is lost is for the runtime
to say, and comes as a sample that is not valid.) Exit code 1: any of it did not hold."""
import argparse
import json
import math
import statistics
import struct
import sys
import time

import session
from compare_views import freeze

sys.path[:0] = [str(session.ROOT / 'tools/swimming_tests')]
from live_symbols import resolve  # noqa: E402

FRESH = .120
SIDE = 25


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--out', required=True)
    p.add_argument('--rounds', type=int, default=4)
    # (the frames and the GPU's counts are not read in one moment: a window is a frame off at its ends, 1 of 48 in 1.5 s)
    p.add_argument('--seconds', type=float, default=6)
    a = p.parse_args()
    g, s = session.game(), session.sim()
    at = {}
    for name in ('TEST_MODE', 'TEST_TAN_X', 'TEST_TAN_Y'):
        found = [int(v, 16) for k, v in resolve(session.pid(), session.vr_bench.DLL, [f'*eye_gaze*{name}*']).items() if name in k and 'cvr_xr' in k]
        if len(found) != 1:
            raise SystemExit(f'{name}: {len(found)} of them')
        at[name] = found[0]

    def look(mode, yaw=0.):
        g.write(at['TEST_TAN_X'], struct.pack('<f', math.tan(math.radians(yaw))))
        g.write(at['TEST_TAN_Y'], struct.pack('<f', 0.))
        g.write(at['TEST_MODE'], struct.pack('<i', mode))
    source = lambda: g.u32('CyberpunkVR_VirtualGeometryGazeSource')  # noqa: E731
    was = {n: g.u32(session.full('VirtualGeometry' + n)) for n in ('Mode', 'GroupTrees', 'GroupTreeLeast', 'ErrorPx')}
    rows = []

    def say(row):
        rows.append(row)
        print(json.dumps(row), flush=True)
        with open(a.out, 'a', encoding='utf-8') as f:
            f.write(json.dumps(row) + '\n')

    def step(n, name, during=None):
        if during is None:
            time.sleep(.6)
            c = session.cuts(g, a.seconds)
            seen = {source()}
        else:
            c, seen = during()
        say(dict(round=n, look=name, sources=sorted(seen), coarser=round(c['clusters_coarser'], 2), triangles=round(c['triangles_left'], 1), clusters=round(c['clusters'], 1), frames=c['frames']))

    def jumps():
        import threading
        stop, seen = threading.Event(), set()

        def run():
            yaw = SIDE
            while not stop.is_set():
                look(1, yaw)
                yaw = -yaw
                end = time.monotonic() + .1
                while time.monotonic() < end:
                    seen.add(source())
                    time.sleep(.002)
        t = threading.Thread(target=run)
        t.start()
        time.sleep(.3)
        seen.clear()
        c = session.cuts(g, a.seconds)
        stop.set()
        t.join()
        return c, seen

    try:
        s.head(yaw=0., pitch=0., roll=0., pos=(0., 1.7, 0.))
        look(0)
        for n, v in (('GroupTreeLeast', 100), ('ErrorPx', 50), ('GroupTrees', 63), ('Mode', 7)):
            g.set32(session.full('VirtualGeometry' + n), v)
        time.sleep(15)
        # (people and cars come and go, and the count with them)
        freeze(True)
        for n in range(a.rounds):
            step(n, 'nobody knows')
            for name, yaw in (('ahead', 0), ('left', -SIDE), ('right', SIDE)):
                look(1, yaw)
                step(n, name)
            step(n, 'jumps', jumps)
            look(2)
            step(n, 'a blink')
            look(1, -SIDE)
            time.sleep(.6)
            before = source()
            t = time.perf_counter()
            look(3, -SIDE)
            while source() and time.perf_counter() - t < 3:
                time.sleep(.0005)
            say(dict(round=n, look='no new sample', before=before, used_for_ms=round((time.perf_counter() - t) * 1000, 1), source=source()))
            step(n, 'grown old')
            look(0)
    finally:
        freeze(False)
        look(0)
        for n, v in was.items():
            g.set32(session.full('VirtualGeometry' + n), v)
    ok, said = verdict(rows)
    print(*said, sep='\n')
    sys.exit(0 if ok else 1)


def verdict(rows):
    """(deliver_v2.py asks this again of the file.)"""
    of = lambda name, k='coarser': [r[k] for r in rows if r['look'] == name]  # noqa: E731
    uniform = of('nobody knows') + of('a blink') + of('grown old')
    looks = 'ahead', 'left', 'right', 'jumps'
    ok = all(len(of(k)) >= 3 for k in (*looks, 'nobody knows', 'a blink', 'grown old', 'jumps')) and len(of('no new sample', 'source')) >= 3
    ok = ok and all(r['sources'] == [0] for r in rows if r['look'] in ('nobody knows', 'a blink', 'grown old')) and all(r['sources'] == [1] for r in rows if r['look'] in looks)
    ok = ok and all(min(of(k)) > max(uniform) for k in looks) and max(uniform) - min(uniform) <= .1 * (min(of('ahead') + of('left') + of('right')) - max(uniform))
    apart = [abs(statistics.median(of(x)) - statistics.median(of(y))) for x, y in (('ahead', 'left'), ('ahead', 'right'), ('left', 'right'))] if ok else [0]
    ok = ok and max(apart) > 3 * max(max(of(k)) - min(of(k)) for k in looks[:3])
    old = of('no new sample', 'used_for_ms')
    # (the sample is up to a frame old already, and it is a frame until the port says what it did with it)
    ok = ok and all(r['before'] == 1 and r['source'] == 0 for r in rows if r['look'] == 'no new sample') and max(old) <= FRESH * 1000 + 80 and min(old) >= 40
    return ok, [f'coarser clusters a frame: nobody knows, a blink, grown old {min(uniform)} to {max(uniform)}; ahead {of("ahead")}, left {of("left")}, right {of("right")}, jumping from side to side {of("jumps")}; the last sample was used for {old} ms',
                'IT HOLDS' if ok else 'IT DOES NOT HOLD']

if __name__ == '__main__':
    main()
