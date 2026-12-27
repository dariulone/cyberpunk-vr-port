"""drive.py -- without and with the chains while a car drives through the city: drive.py [--stops N] [--video NAME].

The car drives itself in the traffic (the port's development command `traffic`), the head turns with every stop. At a
stop the world is frozen (`freeze 1`), the picture is taken twice without the chains and twice with them, and the car
goes on; where it is stuck, another one starts from the next of tour.py's places. What differs in both pairs and in clusters is counted as in compare_views.py."""
import argparse
import math
import re
import statistics
import sys
import time

import compare_views
import session
import tour

sys.path[:0] = [str(session.ROOT / 'tools/sim_harness')]
import devgame  # noqa: E402

OFF, ON = dict(ErrorPx=0, LodCull=0), dict(ErrorPx=50, LodCull=1)


def ask(line, wait):
    return (devgame.cmd(line, wait=wait) or '').strip().split(wait)[-1].strip()


def start(place):
    """A car at one of the tour's places, on its way."""
    if place:
        if ask('traffic status', 'traffic:') != 'no car':
            devgame.cmd('unmount', wait='unmount')
            time.sleep(4)
        tour.land(tour.PLACES[place])
        time.sleep(10)
    devgame.cmd('car', wait='car')
    time.sleep(8)
    devgame.cmd('mount', wait='mount')
    time.sleep(9)
    ask('traffic', 'traffic:')
    time.sleep(6)


def position():
    return tuple(float(v) for v in re.match(r'at (\S+) (\S+) (\S+)', ask('traffic status', 'traffic:')).groups())


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--stops', type=int, default=20)
    p.add_argument('--between', type=float, default=5, help='seconds of driving between two stops')
    p.add_argument('--places', default='downtown,glen,japantown,arroyo,rancho,northside,kabuki,pacifica,badlands,littlechina')
    p.add_argument('--detail', type=int, default=400)
    p.add_argument('--null', action='store_true', help='the chains in both: what this measure makes of nothing')
    p.add_argument('--video', help='instead: this many seconds of the drive, NAME:SECONDS')
    a = p.parse_args()
    g, s = session.game(), session.sim()

    def use(values):
        for name, value in values.items():
            g.set32('CyberpunkVR_VirtualGeometry' + name, value)
    use(dict(Detail=a.detail, Mode=6, LodCheck=1, **ON))
    devgame.cmd('god')
    places = a.places.split(',')
    start(places[0])
    if a.video:
        name, seconds = a.video.split(':')
        out = session.OUT / 'video' / f'{name}.mp4'
        out.unlink(missing_ok=True)
        s.record_start(out, eyes='left', eye_size=1600, fps=30, max_seconds=int(seconds) + 20)
        begin = time.monotonic()
        while (t := time.monotonic() - begin) < float(seconds):
            s.head(yaw=45 * math.sin(2 * math.pi * t / 7), pitch=5 * math.sin(t / 2))
            time.sleep(.011)
        s.head()
        s.record_stop()
        print(out, ask('traffic status', 'traffic:'))
        return
    results, bad, last, next_place = [], 0, None, 1
    for stop in range(a.stops):
        at = position()
        if last and math.dist(at, last) < 3 and next_place < len(places):
            start(places[next_place])
            next_place += 1
            at = position()
        last = at
        moving = time.monotonic() + a.between
        while time.monotonic() < moving:
            s.head(yaw=60 * math.sin(time.monotonic() * 1.3))
            time.sleep(.011)
        n = session.lod(g, .7)
        bad += n['inconsistent'] + n['boxes_out']
        yaw = (0, 50, -50, 25, -90, 90, -25)[stop % 7]
        s.head(yaw=yaw)
        where = ask('traffic status', 'traffic:')
        compare_views.freeze(True)
        time.sleep(1.2)
        stock, lod = [], []
        try:
            for _ in range(2):
                for values, into in ((ON if a.null else OFF, stock), (ON, lod)):
                    use(values)
                    time.sleep(.8)
                    into.append(compare_views.grab(s, 'drive'))
        finally:
            use(ON)
            compare_views.freeze(False)
        left, share, blobs = compare_views.changed(stock, lod)
        name = f'cmpdrive{stop}'
        left.point(lambda v: min(255, v * 6)).resize((left.width // 2, left.height // 2)).save(session.OUT / 'shots' / f'{name}_diff.png')
        stock[-1].save(session.OUT / 'shots' / f'{name}_stock.png')
        lod[-1].save(session.OUT / 'shots' / f'{name}_lod.png')
        results.append((blobs, stop))
        print(f'stop {stop:2} yaw {yaw:4} {where}: over 12: {share[0]:.3f}%  over 32: {share[1]:.3f}%  solid: {blobs:.4f}%  '
              f'instances {n["instances"]:.0f}  waiting {n["waiting"]:.0f}  kept {n["kept"]}  inconsistent {n["inconsistent"]}  outside {n["boxes_out"]}', flush=True)
    s.head()
    use(dict(LodCheck=0))
    print('median', round(statistics.median(b for b, _ in results), 5), 'worst', [(round(b, 4), i) for b, i in sorted(results, reverse=True)[:6]], 'passes that disagreed or stuck out', bad)


if __name__ == '__main__':
    main()
