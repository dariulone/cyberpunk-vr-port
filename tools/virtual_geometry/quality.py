"""quality.py -- outlines, disparity, thin things and normals of mode 7 against the engine's own, in pixels: quality.py --out FILE.

session.py launch first. In a world that stands still the engine's own targets behind the opaque pass are written out by the
port (vg_pictures_*.bin): eight frames of mode 0, the first four after it became mode 7, one at rest, those in which every chunk goes from
the source's detail to what is allowed, the first three after the head was turned away and is back (each against what mode 0
shows behind the same turn: the engine has things missing there itself), and mode 0 once more: all with the very same cameras, the jitter included (it is held). vg_quality.cpp says
how far they are from each other. The limits are the task's (EVIDENCE.md 4.5): outlines both ways p99 at most 0.5 px and
none beyond 1, disparity p99 at most 0.5, no hole, no thin thing lost; of ours: normals p99 at most 5 degrees.
Then, the head turning at 20 degrees a second in that world, captures of three frames that follow each other in modes 0, 7, 0,
7: the engine's motion vectors and the depth of a frame against its cameras. Mode 7 may be off by no more than mode 0 is at its
worst and a tenth of a pixel (p99), half a percent of the pixels.
Some things blink in a world that stands still, in the engine's own frames, too: what all frames of mode 0 have has to be
there, and what is there has to be in one of them (vg_quality.cpp); in how many pixels they differ is said.
Controls: mode 0 against itself has to hold, too, and errors of 16 pixels must not in every view; one eye moved by 1 and by 2 pixels, a wire gone, a hole, normals turned
have to be refused, and vectors a tenth
too short, no vectors, a frame before that is 2 cm off. Exit code 1: a view does not hold, or a control passed."""
import argparse
import json
import math
import shutil
import subprocess
import sys
import threading
import time

import session
from compare_views import freeze

STILL = 1 << 16  # the frames' jitter stands still: the engine's own never comes to the same place twice
TOOL = session.ROOT / 'build/vg-tools/Release/vg_quality.exe'
WANT, STAGE = session.full('VirtualGeometryPictures'), session.full('VirtualGeometryPicturesStage')
FAULTS = 'eye:1', 'eye:2', 'wire', 'normal', 'hole'
VIEWS = ((0, 0), (0, -20), (50, -8), (100, 0), (150, -8), (180, 0), (-50, -8), (-110, 0))


def files():
    return sorted(session.vr_bench.PLUGIN_LOG.glob('vg_pictures_*.bin'), key=lambda p: int(p.stem.split('_')[2]))


def heads(paths):
    """The frames, with their cameras."""
    out = {}
    for p in paths:
        said = subprocess.run([TOOL, 'head', p], capture_output=True, text=True, check=True)
        h = json.loads(said.stdout)
        out[h['frame']] = dict(path=p, frame=h['frame'], mode=h['mode'], clip=(*h['clip'], *h['origin']))
    return [out[k] for k in sorted(out)]


def take(g, n, do=None):
    """`n` frames that follow each other; `do` once they are being taken."""
    for p in files():
        p.unlink()
    g.set32(WANT, n)
    if do:
        do()
    end = time.monotonic() + 60
    while g.u32(WANT) and time.monotonic() < end:
        time.sleep(.05)
    g.set32(WANT, 0)
    seen, size = -1, 0
    while seen != size:  # those the card is not through with yet
        seen = size
        time.sleep(.7)
        size = sum(p.stat().st_size for p in files())
    return heads(files())


def compare(references, others, fault=None, where=None):
    """A result for each of `others`, against what all the references have and what any of them has; `where`: only where that
    picture shows another surface than the first reference."""
    r = subprocess.run([TOOL, 'compare', ';'.join(str(a['path']) for a in references), *(b['path'] for b in others), *(['--fault', fault] if fault else []), *(['--where', where['path']] if where else [])], capture_output=True, text=True)
    if r.returncode not in (0, 1):
        raise SystemExit(f'vg_quality: {r.stderr.strip()}')
    return [json.loads(x) for x in r.stdout.splitlines()]


def capture(g):
    """The folder of three frames of both eyes, motion vectors included."""
    root = session.vr_bench.PLUGIN_LOG / 'framegen-capture'
    before = {d.name for d in root.iterdir()} if root.exists() else set()
    g.set32('CyberpunkVR_FramegenCapture', 1)
    end = time.monotonic() + 25
    while (state := g.i32('CyberpunkVR_FramegenCapture')) not in (2, -1) and time.monotonic() < end:
        time.sleep(.05)
    g.set32('CyberpunkVR_FramegenCapture', 0)
    new = [d for d in root.iterdir() if d.name not in before] if root.exists() else []
    return new[0] if state == 2 and len(new) == 1 else None


def motion(g, s, a, put, say):
    folder = session.OUT / 'pictures'
    over = threading.Event()

    def sweep():
        t0 = time.monotonic()
        while not over.wait(1 / 120):
            t = (time.monotonic() - t0) / 2 % 2
            s.head(yaw=20 * (2 * (t if t < 1 else 2 - t) - 1), pitch=-5., roll=0., pos=(0., 1.7, 0.))

    def off(folder_, fault=None):
        """The worst of both eyes and of the two frames that have one before them."""
        doc, worst = json.loads((folder_ / 'capture.json').read_text(encoding='utf-8')), {}
        for k in (1, 2):
            for e in (0, 1):
                now, was = (doc['frames'][i]['eyes'][e] for i in (k, k - 1))
                camera = lambda c: [*c['position'], *c['right'], *c['up'], *c['forward'], *map(math.tan, c['fov']), c['planes'][0], min(c['planes'][1], 1e7)]  # noqa: E731
                f = folder / 'view.txt'
                f.write_text('\n'.join([' '.join(map(repr, now['depth'][:2] + now['motionScale'])), *(' '.join(map(repr, camera(c))) for c in (now, was)),
                                        *(str(folder_ / f'f{i}_e{e}_{kind}.raw') for i, kind in ((k, 'depth'), (k - 1, 'depth'), (k, 'motion')))]) + '\n', encoding='utf-8')
                r = subprocess.run([TOOL, 'motion', f, *(['--fault', fault] if fault else [])], capture_output=True, text=True)
                if r.returncode:
                    raise SystemExit(f'vg_quality motion: {r.stderr.strip()}')
                for n, v in json.loads(r.stdout).items():
                    if not isinstance(v, str):
                        worst[n] = max(worst.get(n, 0), v)
        return worst
    sweeping = threading.Thread(target=sweep)
    s.head(yaw=0., pitch=-5., roll=0., pos=(0., 1.7, 0.))
    time.sleep(3)
    freeze(True)
    g.set32(STAGE, 99)
    g.set32(WANT, 1 << 30)
    session.with_framegen()
    taken = {0: [], 7: []}
    try:
        sweeping.start()
        for mode in (0, 7, 0, 7):
            put(Mode=mode)
            time.sleep(2)
            for _ in range(3):
                d = capture(g)
                if d:
                    taken[mode].append(d)
                time.sleep(.6)
        rows = {m: [off(d) for d in v] for m, v in taken.items()}
        most = {n: max((r[n] for r in rows[0]), default=None) for n in ('off_p99', 'off_beyond_half', 'another_surface_before')}
        room = dict(off_p99=.1, off_beyond_half=.005, another_surface_before=.005)
        holds = lambda r: r['camera_moved_px'] > 1 and all(r[n] <= most[n] + room[n] for n in room)  # noqa: E731
        whole = len(rows[0]) >= 4 and len(rows[7]) >= 4
        if not whole:
            say('turning', f'motion: {len(rows[0])} and {len(rows[7])} captures', {}, False)
        for m, v in rows.items():
            for r in v:
                say('turning', f'motion, mode {m}', dict(motion=r), whole and holds(r))
        for fault in ('slower', 'none', 'jump'):
            for d in taken[7][:1]:
                r = off(d, fault)
                say('turning', 'control motion ' + fault, dict(motion=r), not holds(r))
    finally:
        over.set()
        sweeping.join()
        g.set32(WANT, 0)
        session.panel_back()
        freeze(False)
        for d in taken[0] + taken[7]:
            shutil.rmtree(d)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--out')
    p.add_argument('--trees', type=int, default=31)
    p.add_argument('--px', type=int, default=50)
    p.add_argument('--least', type=int, default=500)
    p.add_argument('--stage', type=int, default=6)
    p.add_argument('--views', type=int, default=len(VIEWS))
    p.add_argument('--references', type=int, default=8, help='frames of mode 0 a view is held against')
    p.add_argument('--motion', type=int, default=1)
    p.add_argument('--keep', help='the pairs that do not hold are kept in this folder')
    a = p.parse_args()
    g, s = session.game(), session.sim()
    ok, worst, active, coarse = True, {}, {}, []
    was = {n: g.u32(session.full('VirtualGeometry' + n)) for n in ('Mode', 'GroupTrees', 'GroupTreeLeast', 'ErrorPx')}
    folder = session.OUT / 'pictures'
    folder.mkdir(parents=True, exist_ok=True)

    def put(**v):
        for n, x in v.items():
            g.set32(session.full('VirtualGeometry' + n), x)

    def keep(h, name):
        to = folder / f'{name}-{h["frame"]}.bin'
        h['path'].replace(to)
        return dict(h, path=to)

    def say(view, what, r, good):
        nonlocal ok
        ok &= good
        row = dict(view=view, what=what, ok=good, trees=a.trees, px=a.px, **r)
        if a.out:
            with open(a.out, 'a', encoding='utf-8') as f:
                f.write(json.dumps(row) + '\n')
        if 'motion' in r:
            if not good or 'mode 0' not in what:
                print(f'{view} {what:22}', json.dumps(r['motion']), 'ok' if good else 'FAILED', flush=True)
        elif r:
            e = r['eyes']
            worst[what.split(', frame')[0]] = max(worst.get(what.split(', frame')[0], (0, 0, 0, 0, 0)), tuple(max(x[a][b] if b else x[a] for x in e) for a, b in (('outline', 'max'), ('outline', 'p99'), ('disparity', 'p99'), ('holes', None), ('normals', 'p99'))))
            if good:
                return
            print(f'{view} {what:22}', ' | '.join(f"outline p99 {x['outline']['p99']} max {x['outline']['max']} disparity p99 {x['disparity']['p99']} holes {x['holes']} thin lost {x['thin']['lost']} of {x['thin']['pixels']} normals p99 {x['normals']['p99']}" for x in e), 'ok' if good else 'FAILED', flush=True)
        else:
            print(view, what, 'FAILED', flush=True)
    try:
        put(GroupTrees=a.trees, GroupTreeLeast=a.least, ErrorPx=a.px)
        g.set32(STAGE, a.stage | STILL)
        for yaw, pitch in VIEWS[:a.views]:
            view = f'{yaw},{pitch}'
            put(Mode=7)
            s.head(yaw=float(yaw), pitch=float(pitch), roll=0., pos=(0., 1.7, 0.))
            time.sleep(4)
            freeze(True)
            time.sleep(1.5)

            def turn():
                time.sleep(.12)  # some frames of where the head was
                s.head(yaw=float(yaw), pitch=float(pitch), roll=0., pos=(0., 1.7, 0.))  # noqa: B023

            def at_rest():
                """A frame of the head at rest: two that follow each other have the same cameras."""
                for _ in range(8):
                    time.sleep(1)
                    got = take(g, 2)
                    if len(got) == 2 and got[0]['clip'] == got[1]['clip']:
                        return got[1]
                return None

            def held(what, frames):
                """Every one of these frames against mode 0's."""
                for n, (h, r) in enumerate(zip(frames, compare(stock, frames) if frames else []), 1):
                    say(view, f'{what} {n}', r, r['holds'] and r['cameras_apart'] == 0)
                    if a.keep and not r['holds']:
                        to = session.Path(a.keep)
                        to.mkdir(parents=True, exist_ok=True)
                        for x, w in ((stock[0], 'engine'), (h, 'mode7')):
                            (to / f'{view.replace(",", "_")}-{what.replace(" ", "-")}-{n}-{w}.bin').write_bytes(x['path'].read_bytes())

            def later(**v):
                time.sleep(.12)
                put(**v)
            try:
                put(Mode=0)
                stock = at_rest()
                if not stock:
                    say(view, 'the head was never at rest', {}, False)
                    continue
                stock = [keep(stock, '0')]
                same = lambda got: [h for h in got if h['clip'] == stock[0]['clip']]  # noqa: B023, E731
                for _ in range(a.references - 1):  # (what blinks in a world that stands still has its time to)
                    time.sleep(.45)
                    stock += [keep(h, '0') for h in same(take(g, 1))]
                # mode 0 becomes mode 7: its first frames
                held('mode 0 to 7, frame', [h for h in same(take(g, 9, lambda: later(Mode=7))) if h['mode'] == 7][:4])
                time.sleep(2)
                cuts = session.cuts(g, 1)
                did = {n: round(cuts[n], 1) for n in ('walks', 'clusters', 'clusters_out_of_view', 'clusters_turned_away', 'clusters_hidden', 'clusters_coarser', 'clusters_left')}
                for n in ('clusters_hidden', 'clusters_coarser'):
                    active[n] = active.get(n, 0) + did[n]
                print(view, json.dumps(did), flush=True)
                if a.out:
                    with open(a.out, 'a', encoding='utf-8') as f:
                        f.write(json.dumps(dict(view=view, what='mode 7 at rest, a frame', ok=True, cuts=did)) + '\n')
                held('at rest', same(take(g, 1)))
                # what 32 times the error would look like
                put(ErrorPx=32 * a.px)
                time.sleep(2)
                for h in same(take(g, 1)):
                    coarse += compare(stock, [h])
                    say(view, 'errors of 16 px', coarse[-1], True)
                # every chunk of the source's detail, and from one frame to the next of what is allowed
                put(ErrorPx=0)
                time.sleep(1.5)
                held('0 px to the allowed, frame', same(take(g, 8, lambda: later(ErrorPx=a.px))))
                # the head turns away and comes back: the first frames it is there again. The engine itself has things missing in
                # them (a car, for two frames): each has to be one of the pictures mode 0 gives behind the same turn
                back = {}
                for mode in (7, 0):
                    put(Mode=mode)
                    s.head(yaw=float(yaw + 35), pitch=float(pitch), roll=0., pos=(0., 1.7, 0.))
                    time.sleep(3)
                    got = same(take(g, 24, lambda: (time.sleep(.12), s.head(yaw=float(yaw), pitch=float(pitch), roll=0., pos=(0., 1.7, 0.)))))[:3]  # noqa: B023
                    back[mode] = [keep(h, f'b{mode}') for h in got]
                if len(back[7]) != 3 or len(back[0]) != 3:
                    say(view, 'back from a turn: no frames', {}, False)
                for n, r in enumerate(compare(stock, back[0]) if back[0] else [], 1):
                    say(view, f'mode 0 back from a turn, frame {n}', r, True)  # what the engine leaves out: told, not judged
                for n, r in enumerate(compare(stock + back[0], back[7]) if back[7] else [], 1):
                    say(view, f'back from a turn, frame {n}', r, r['holds'] and r['cameras_apart'] == 0)
                time.sleep(1.5)
                again = same(take(g, 1))
                if not again:
                    say(view, 'mode 0 again: other cameras', {}, False)
                    continue
                r = compare(stock, again[:1])[0]
                say(view, 'mode 0 twice', r, r['holds'])
                for fault in FAULTS:
                    r = compare(stock, again[:1], fault)[0]
                    say(view, 'control ' + fault, r, not r['holds'])
                print(view, 'ok' if ok else 'NOT ok', ' '.join(f'{n}: {v}' for n, v in worst.items() if 'control' not in n), flush=True)
            finally:
                worst.clear()
                freeze(False)
                for x in folder.glob('*.bin'):
                    x.unlink()
                for x in files():
                    x.unlink()
        # (in one view or another: not every one has something that much could be seen of)
        refused = sum(not r['holds'] for r in coarse)
        print(f'errors of 16 px are refused in {refused} of {len(coarse)} views; left out and coarser at 0.5 px: {active}')
        if not refused or min(active.values(), default=0) <= 0:
            say('all', 'nothing was coarser, or 16 px were not seen', {}, False)
        if a.motion:
            motion(g, s, a, put, say)
    finally:
        g.set32(WANT, 0)
        g.set32(STAGE, 6)
        for n, v in was.items():
            g.set32(session.full('VirtualGeometry' + n), v)
        s.head(yaw=0., pitch=0., roll=0., pos=(0., 1.7, 0.))
    print('every view holds, every control is refused' if ok else 'IT DOES NOT HOLD')
    sys.exit(0 if ok else 1)


if __name__ == '__main__':
    main()
