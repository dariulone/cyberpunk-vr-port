"""dense_quality.py -- meshes drawn from files (groups/giant.rs) in the engine's own depth and normals of both eyes.

    session.py launch, then: dense_quality.py --at X,Y,Z --view YAW,PITCH [--view ...] [--out FILE]

The world stands still, all pictures have the same cameras (quality.py), and are taken behind stage 7. Against frames of mode 7 without the files:
  relief     the frame with them. It is another surface: outlines move by as much as the relief is; holes must not be there
             (vg_quality.cpp: pixels away from every outline whose depth is another surface's), and the eyes have to agree
             (disparity) as they do without.
  steady     frames with them against others with them: what is there has to be in one of them, in every pixel.
  without    once more without them: what the comparison itself cannot tell apart.
  turns      the head turns away and is back, many times, with them and without by turns: the first frames after it, against
             those at rest, where the files show another surface than the engine does (elsewhere nothing is theirs). The engine has things missing there itself: with them it may not be more than its worst (or
             300 pixels) in more than one frame of twenty.
Exit code 1: a hole, eyes that do not agree, or frames that are not steady."""
import argparse
import json
import sys
import time

import quality
import session
from compare_views import freeze

GIANT = session.full('VirtualGeometryGiant')
STAGE = 7  # (what changes its level is not drawn in stage 6 but in this one, for some 8 frames: the engine's own draws are, too)


LEAST = 300  # pixels


def settled(frames, clip):
    """Those with these cameras, the first of them left out: a picture's cameras are noted when its span begins, which may be
    after the next frame's were set (pictures.rs), so that one that still shows the turn may already say it is over."""
    return [h for was, h in zip(frames, frames[1:]) if h['clip'] == clip == was['clip']]


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--at', help='where the player is put')
    p.add_argument('--view', action='append', help='YAW,PITCH of the head')
    p.add_argument('--height', type=float, default=1.7, help='of the head')
    p.add_argument('--turns', type=int, default=12)
    p.add_argument('--tell', action='store_true', help='every turn')
    p.add_argument('--other', action='store_true', help='what is drawn is not the chunk at all: how far it is from it is told, not judged')
    p.add_argument('--out')
    a = p.parse_args()
    g, s = session.game(), session.sim()
    folder = session.OUT / 'pictures'
    folder.mkdir(parents=True, exist_ok=True)
    good = True
    if a.at:
        import devgame
        for _ in range(2):
            devgame.cmd('teleport {} {} {}'.format(*a.at.split(',')), wait='teleport')
            time.sleep(1.5)
    g.set32(session.full('VirtualGeometryMode'), 7)
    g.set32(quality.STAGE, STAGE | quality.STILL)

    def keep(h, name):
        to = folder / f'{name}-{h["frame"]}.bin'
        h['path'].replace(to)
        return dict(h, path=to)

    def say(view, what, r, judged=True):
        nonlocal good
        eyes = [dict(outline_p99=e['outline']['p99'], outline_max=e['outline']['max'], disparity_p99=e['disparity']['p99'], holes=e['holes'], thin_lost=e['thin']['lost'], normals_p99=e['normals']['p99']) for e in r['eyes']]
        fine = all(e['holes'] == 0 and e['disparity_p99'] <= .5 for e in eyes) and (what == 'relief' or all(e['outline_max'] <= 1 for e in eyes))
        good &= fine or not judged
        print(f'{view:10} {what:28}', ' | '.join(' '.join(f'{k} {v}' for k, v in e.items()) for e in eyes), 'ok' if fine else 'FAILED' if judged else 'told', flush=True)
        if a.out:
            with open(a.out, 'a', encoding='utf-8') as f:
                f.write(json.dumps(dict(at=a.at, view=view, what=what, ok=fine, eyes=eyes)) + '\n')
    try:
        for view in a.view or ['0,0']:
            yaw, pitch = map(float, view.split(','))
            pose = lambda y=yaw: s.head(yaw=y, pitch=pitch, roll=0., pos=(0., a.height, 0.))  # noqa: B023, E731
            pose()
            g.set32(GIANT, 1)
            time.sleep(5)
            freeze(True)
            time.sleep(8)  # (the head comes to rest)
            try:
                stock, shown = [], []
                clip = None
                for on, to in ((0, stock), (1, shown), (0, stock), (1, shown)):
                    g.set32(GIANT, on)
                    time.sleep(2)
                    for _ in range(3):
                        got = quality.take(g, 1)
                        clip = clip or got[0]['clip']
                        to += [keep(h, f'{on}') for h in got if h['clip'] == clip]
                for r in quality.compare(stock[:3], shown[:1]):
                    say(view, 'relief', r, judged=not a.other)
                for r in quality.compare(shown[:3], shown[3:]):
                    say(view, 'steady', r)
                for r in quality.compare(stock[:3], stock[3:4]):
                    say(view, 'without', r)
                turns = {0: [], 1: []}
                for turn in range(a.turns):
                    for on in (0, 1) if turn % 2 else (1, 0):
                        g.set32(GIANT, on)
                        pose(yaw + 60)
                        time.sleep(2.5)
                        got = settled(quality.take(g, 14, lambda: (time.sleep(.12), pose())), clip)[:3]  # noqa: B023
                        for r in quality.compare(shown if on else stock, got, where=(stock if on else shown)[0]) if got else []:
                            turns[on].append(max(e['holes'] + e['outline']['beyond_1'] for e in r['eyes']))
                        if a.tell:
                            print('   turn', turn, 'with' if on else 'without', turns[on][-3:], 'frames', [h['frame'] for h in got], {k: g.u64(session.full('VirtualGeometryGiantState'), i) for k, i in (('state', 0), ('missing', 5), ('lost', 6), ('no_place', 10), ('walks', 12), ('by_tree', 16), ('slots', 17))}, flush=True)
                        if on and not g.u32(GIANT):
                            print(f'{view:10} turn {turn}: the files switched themselves off', 'FAILED', flush=True)
                            good = False
                if a.turns:
                    worst = max(turns[0], default=0)
                    more = sum(n > max(worst, LEAST) for n in turns[1])
                    fine = min(map(len, turns.values())) >= 2 * a.turns and more <= len(turns[1]) // 20
                    good &= fine
                    tell = {('with' if on else 'without'): dict(frames=len(v), median=sorted(v)[len(v) // 2] if v else None, worst=max(v, default=None)) for on, v in turns.items()}
                    print(f'{view:10} after {a.turns} turns, pixels that are not as at rest:', json.dumps(tell), f'{more} frames with more than the worst without', 'ok' if fine else 'FAILED', flush=True)
                    if a.out:
                        with open(a.out, 'a', encoding='utf-8') as f:
                            f.write(json.dumps(dict(at=a.at, view=view, what='turns', ok=fine, **tell)) + '\n')
            finally:
                freeze(False)
                for x in [*folder.glob('*.bin'), *quality.files()]:
                    x.unlink()
    finally:
        g.set32(quality.WANT, 0)
        g.set32(quality.STAGE, 6)
        g.set32(GIANT, 1)
    print('it holds' if good else 'IT DOES NOT HOLD')
    sys.exit(0 if good else 1)


if __name__ == '__main__':
    main()
