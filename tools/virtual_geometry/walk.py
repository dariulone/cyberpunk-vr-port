"""Records the same walk of the running session: walk.py NAME [--set Mode=6,Detail=400] [--seconds 20].

The left stick forward for half the time and back for the other half, the head turning all along; an MP4 of one eye
(or both) in build/vg-session/video."""
import argparse
import math
import time

import session

p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
p.add_argument('name')
p.add_argument('--set', default='Mode=6', help='exports after CyberpunkVR_VirtualGeometry')
p.add_argument('--seconds', type=float, default=20)
p.add_argument('--eyes', default='left')
p.add_argument('--size', type=int, default=1600)
p.add_argument('--turn', type=float, default=35, help='degrees the head turns to either side')
p.add_argument('--period', type=float, default=5, help='seconds a turn there and back takes')
p.add_argument('--stick', type=float, default=.8)
a = p.parse_args()
g, s = session.game(), session.sim()
for item in a.set.split(','):
    name, value = item.split('=')
    g.set32('CyberpunkVR_VirtualGeometry' + name, int(value))
s.head()
time.sleep(3)
out = session.OUT / 'video' / f'{a.name}.mp4'
out.parent.mkdir(parents=True, exist_ok=True)
out.unlink(missing_ok=True)
s.record_start(out, eyes=a.eyes, eye_size=a.size, fps=30, max_seconds=int(a.seconds + 20))
begin = time.monotonic()
try:
    while (t := time.monotonic() - begin) < a.seconds:
        s.stick('left', 0., a.stick if t < a.seconds / 2 else -a.stick)
        s.head(yaw=a.turn * math.sin(2 * math.pi * t / a.period), pitch=8 * math.sin(2 * math.pi * t / (a.period * 1.7)))
        time.sleep(.011)
finally:
    s.stick('left', 0., 0.)
    s.head()
    try:
        print(s.record_stop())
    except TimeoutError:  # the simulator misses a command now and then
        print(s.record_stop())
print(out, out.stat().st_size, session.lod(g, 1))
