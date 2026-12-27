"""Stock against LOD from many views of the running session: compare_views.py [--px 50] [--views 10].

Every view is taken stock, LOD, LOD, stock, stock, LOD. What changes between two captures of the same mode is the
scene's own (lights, screens, traffic); a pixel counts when every LOD picture differs from every stock one by more than
they differ among themselves. Prints the share of such pixels and writes a picture of them for the worst views.

"lines" counts single pixels, each eye by itself, with nothing filtered: a wire one pixel wide that is gone counts as
long as it is. "solid" is what is left of clusters after a 3x3 erosion, for the eye; it cannot see a line.
--selftest draws lines of 1 and 2 pixels into one eye of two pictures and fails when they are not found."""
import argparse
import itertools
import json
import sys
import time

from PIL import Image, ImageChops, ImageFilter, ImageOps

import session

VIEWS = [(0, 0), (45, 0), (90, -5), (135, 0), (180, 0), (-135, -10), (-90, 0), (-45, 5), (0, -45), (60, 25), (-60, -35), (150, 20)]


def grab(s, name):
    (session.OUT / 'shots').mkdir(parents=True, exist_ok=True)
    session.prune_shots()
    for tries in range(3):
        try:
            s.shot(session.OUT / 'shots' / name, eyes='both', eye_size=0, fmt='png', timeout=20)
            break
        except TimeoutError:  # the simulator misses a command now and then
            if tries == 2:
                raise
    return Image.open(session.OUT / 'shots' / f'{name}_SBS.png').convert('RGB')


def gray(a, b):
    r, g, b = ImageChops.difference(a, b).split()
    return ImageChops.lighter(ImageChops.lighter(r, g), b)


def changed(stock, lod):
    """What the LOD pictures have that neither stock one has, and the shares of it over 12, over 32 and in clusters."""
    between = None
    for x in stock:
        for y in lod:
            d = gray(x, y)
            between = d if between is None else ImageChops.darker(between, d)
    own = None
    for side in (stock, lod):
        for x, y in itertools.combinations(side, 2):
            d = gray(x, y)
            own = d if own is None else ImageChops.lighter(own, d)
    own = own.filter(ImageFilter.MaxFilter(5))
    left = ImageChops.subtract(between, own)
    histogram = left.histogram()
    n = sum(histogram)
    share = [100 * sum(histogram[t:]) / n for t in (12, 32)]
    # clusters: a lost triangle covers neighbours, noise does not
    solid = left.point(lambda v: 255 if v > 16 else 0).filter(ImageFilter.MinFilter(3))
    blobs = 100 * solid.histogram()[255] / n
    return left, share, blobs


LINE = 16


def lines(left):
    """Pixels over LINE that no noise explains, by eye."""
    w = left.width // 2
    return [sum(left.crop((e * w, 0, e * w + w, left.height)).histogram()[LINE:]) for e in (0, 1)]


def selftest():
    """Lines drawn on purpose into the second picture of a pair: every one has to be counted, in its eye alone."""
    base = Image.effect_noise((2000, 1000), 40).convert('RGB')
    failed = 0
    for width in (1, 2):
        for eye in (0, 1):
            for shift in (24, 60):
                lod = base.copy()
                x = 1000 * eye + 300
                for y in range(200, 700):
                    for k in range(width):
                        p = base.getpixel((x + k, y))
                        lod.putpixel((x + k, y), tuple(v + shift if v < 128 else v - shift for v in p))
                left, _, blobs = changed([base, base], [lod, lod])
                found = lines(left)
                ok = found[eye] == 500 * width and found[1 - eye] == 0
                failed += not ok
                print(f'line of {width} px, eye {eye}, by {shift}: found {found}, solid {blobs:.4f}% {"ok" if ok else "MISSED"}')
    raise SystemExit(1 if failed else 0)


def freeze(on):
    """The world stands still (the port's development command): steam, screens and shadows are the same in every picture."""
    sys.path[:0] = [str(session.ROOT / 'tools/sim_harness')]
    import devgame
    devgame.cmd(f'freeze {int(on)}', wait='freeze:')


def view(g, s, a, yaw, pitch, where=''):
    """One view, both sides of it `a.rounds` times; the share of it that differs in clusters."""
    s.head(yaw=yaw, pitch=pitch)
    a.use(1)
    time.sleep(4)  # the view's chains
    if a.freeze:
        freeze(True)
        time.sleep(1.2)
    stock, lod = [], []
    try:
        for n in range(a.rounds):
            for side, into in ((0, stock), (1, lod))[::1 - n % 2 * 2]:
                a.use(side)
                time.sleep(.7)
                into.append(grab(s, 'cmp'))
    finally:
        if a.freeze:
            freeze(False)
    left, share, blobs = changed(stock, lod)
    name = f'{"cmp" if a.mode else "null"}{where}_{yaw}_{pitch}'.replace('-', 'm')
    left.point(lambda v: min(255, v * 6)).resize((left.width // 2, left.height // 2)).save(session.OUT / 'shots' / f'{name}_diff.png')
    stock[-1].save(session.OUT / 'shots' / f'{name}_stock.png')
    lod[-1].save(session.OUT / 'shots' / f'{name}_lod.png')
    thin = lines(left)
    kept = session.lod(g, 1)['kept'] if a.mode else None
    print(f'{where} yaw {yaw:4} pitch {pitch:3}: over 12: {share[0]:.3f}%  over 32: {share[1]:.3f}%  lines L {thin[0]:6} R {thin[1]:6}  solid: {blobs:.4f}%  kept {kept}', flush=True)
    if a.out:
        with open(a.out, 'a', encoding='utf-8') as f:
            f.write(json.dumps(dict(place=where, yaw=yaw, pitch=pitch, base=a.base, test=a.test or f'Mode={a.mode}', px=a.px, frozen=a.freeze, size=left.size, over12=share[0], over32=share[1], lines=thin, solid=blobs, kept=kept)) + '\n')
    return blobs, where, yaw, pitch


SAME_POSE = 40


def apart(a, b):
    """How far two pictures are from being taken from one pose: the mean difference of small gray copies (0..255), made
    equally bright: the exposure still follows a throw. Up to 25 within a pose, 60 and more between two."""
    small = [ImageOps.equalize(i.convert('L').resize((480, 242), Image.BOX)) for i in (a, b)]
    histogram = ImageChops.difference(*small).histogram()
    return sum(i * n for i, n in enumerate(histogram)) / sum(histogram)


def turns(g, s, a):
    """The head thrown from view to view, a picture as soon as it is there: the same way in both modes, twice.
    (Turned only: moved, it takes the player along, and no two pictures are from one place.)
    A picture may be older than the throw. Two of a side from different poses would hide everything behind what they
    differ in, so each is held against one taken at rest, and the throw is repeated until it shows its own pose."""
    import random
    r = random.Random(a.seed)
    poses = [dict(yaw=r.uniform(-180, 180), pitch=r.uniform(-50, 35), roll=r.uniform(-20, 20)) for _ in range(a.turns)]
    taken, rest = {}, {}
    a.use(1)
    for i, p in enumerate(poses):  # what the views draw is loaded, and has its chains
        s.head(**p)
        time.sleep(2)
        rest[i] = grab(s, 'rest')
    time.sleep(3)
    again = 0
    for run in range(4):
        a.use(run % 2)
        for i, p in enumerate(poses):
            for tries in range(8):
                s.head(**poses[i - 1])
                time.sleep(.6)
                s.head(**p)
                time.sleep(a.wait + .03 * tries)
                taken[i, run] = grab(s, f'turn{i}_{run}')
                if apart(taken[i, run], rest[i]) < SAME_POSE:
                    break
                again += 1
    results = []
    for i, p in enumerate(poses):
        off = max(apart(taken[i, run], rest[i]) for run in range(4))
        left, share, blobs = changed([taken[i, 0], taken[i, 2]], [taken[i, 1], taken[i, 3]])
        left.point(lambda v: min(255, v * 6)).save(session.OUT / 'shots' / f'turn{i}_diff.png')
        if off < SAME_POSE:
            results.append((round(blobs, 4), i))
        print(f"turn {i:2} yaw {p['yaw']:6.1f} pitch {p['pitch']:5.1f}: over 12: {share[0]:.3f}%  over 32: {share[1]:.3f}%  solid: {blobs:.4f}%  from the pose at rest {off:.1f}{'' if off < SAME_POSE else ' INVALID'}", flush=True)
    s.head()
    print('worst', sorted(results, reverse=True)[:5], 'mean', round(sum(b for b, _ in results) / max(1, len(results)), 4), 'valid', len(results), 'of', len(poses), 'thrown again', again)


def parser():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--px', type=int, default=50)
    p.add_argument('--views', type=int, default=len(VIEWS))
    p.add_argument('--rounds', type=int, default=3)
    p.add_argument('--mode', type=int, default=6, help='0: stock against stock, what this measure makes of nothing')
    p.add_argument('--base', default='Mode=0', help='the exports (after CyberpunkVR_VirtualGeometry) of the reference')
    p.add_argument('--test', help='and of what is compared with it, instead of --mode')
    p.add_argument('--freeze', action='store_true', help='the world stands still while a view is taken')
    p.add_argument('--turns', type=int, default=0, help='instead: the head thrown about this many times')
    p.add_argument('--wait', type=float, default=.1, help='seconds from a throw to its picture')
    p.add_argument('--seed', type=int, default=1)
    p.add_argument('--out', help='a line of JSON for every view is added to this file')
    p.add_argument('--selftest', action='store_true')
    return p


def ready(a):
    g, s = session.game(), session.sim()
    session.without_panel()
    g.set32('CyberpunkVR_VirtualGeometryErrorPx', a.px)
    sides = [[item.split('=') for item in side.split(',')] for side in (a.base, a.test or f'Mode={a.mode}')]

    def use(side):
        for name, value in sides[side]:
            g.set32('CyberpunkVR_VirtualGeometry' + name, int(value))
    a.use = use
    return g, s


def main():
    a = parser().parse_args()
    if a.selftest:
        selftest()
    g, s = ready(a)
    if a.turns:
        return turns(g, s, a)
    results = [view(g, s, a, yaw, pitch) for yaw, pitch in VIEWS[:a.views]]
    s.head()
    print('worst', sorted(results, reverse=True)[:3])


if __name__ == '__main__':
    main()
