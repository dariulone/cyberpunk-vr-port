"""Drives the running session until it dies or the time is up: the same head moves and captures for every variant.

  stress.py VARIANT [--minutes 4]
    off      mode 0 throughout (the control)
    on       mode 6 throughout
    toggle   0 -> 6 -> 0, a few seconds each
"""
import argparse
import json
import random
import time

import session


def alive():
    try:
        return bool(session.vr_bench.game_running())
    except Exception:
        return False


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('variant', choices=('off', 'on', 'toggle'))
    p.add_argument('--minutes', type=float, default=4)
    p.add_argument('--seed', type=int, default=1)
    p.add_argument('--still', action='store_true', help='the head stays in the neutral pose, no captures')
    p.add_argument('--set', nargs='*', default=[], help='Name=Value exports for the run')
    a = p.parse_args()
    rnd = random.Random(a.seed)
    g, s = session.game(), session.sim()
    mode = 6 if a.variant == 'on' else 0
    for item in a.set:
        name, value = item.split('=')
        g.set32(session.full(name), int(value, 0))
    if a.still:
        s.head()
    g.set32('CyberpunkVR_VirtualGeometryMode', mode)
    begin = time.monotonic()
    switches = shots = frames = 0
    log = []
    path = session.OUT / f'stress-{a.variant}.json'
    try:
        while time.monotonic() - begin < a.minutes * 60:
            if a.variant == 'toggle':
                mode = 6 - mode
                g.set32('CyberpunkVR_VirtualGeometryMode', mode)
                switches += 1
            wait = rnd.uniform(1.5, 6)
            log.append((round(time.monotonic() - begin, 2), time.strftime('%H:%M:%S'), mode))
            until = time.monotonic() + wait
            if a.still:
                time.sleep(1)
                if not alive() or g.ring_counts()[1] == frames:
                    raise RuntimeError('no new frames')
                frames = g.ring_counts()[1]
                continue
            yaw = rnd.choice((0., 0., 40., -60., 120., 180.))
            s.head(yaw=yaw, pitch=rnd.choice((0., 0., -30., 20.)), roll=0., pos=(rnd.uniform(-.3, .3), 1.7, rnd.uniform(-.3, .3)))
            if rnd.random() < .4:
                s.shot(session.OUT / 'shots' / 'stress', eyes='both', eye_size=0, fmt='png', timeout=30)
                shots += 1
            time.sleep(max(0, until - time.monotonic()))
            if not alive():
                raise RuntimeError('the game is gone')
        verdict = 'survived'
    except Exception as e:
        verdict = f'{type(e).__name__}: {e}'
    result = dict(variant=a.variant, still=a.still, set=a.set, verdict=verdict, seconds=round(time.monotonic() - begin, 1), switches=switches, shots=shots,
                  alive=alive(), last=log[-4:])
    if result['alive'] and verdict == 'survived':
        s.head()
        g.set32('CyberpunkVR_VirtualGeometryMode', 0)
    path.write_text(json.dumps(result, indent=1), encoding='utf-8')
    print(json.dumps(result))


if __name__ == '__main__':
    main()
