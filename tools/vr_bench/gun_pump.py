"""The one-hand pump: a pump shotgun carried by its fore-end in the left hand, the left grip and trigger held, a sharp
pull of the hand back along the bore opens the action (the receiver runs on by its inertia), a push forward shuts it.

    py -3.13 -B tools/vr_bench/gun_pump.py [weapon] [video name] [pull m] [pull s]
"""
import os
import re
import struct
import subprocess
import sys
import time

import hud_session as hs

weapon = sys.argv[1] if len(sys.argv) > 1 else 'Items.Preset_Carnage_Default'
name = sys.argv[2] if len(sys.argv) > 2 else None
pull = float(sys.argv[3]) if len(sys.argv) > 3 else 0.12
pull_s = float(sys.argv[4]) if len(sys.argv) > 4 else 0.06
s = hs.load()
pid = s['pid']
h = hs.Hands(pid)
game = hs.vb.Game(pid, symbols=['CyberpunkVR_RuntimeDiagnostics'])
sym = {k: hs.symbol(pid, 'CyberpunkVR_' + k) for k in ('DebugTwoHandDist', 'TwoHandRadius', 'TwoHandActive')}


def peek(k, fmt='<f'):
    return struct.unpack(fmt, game.read(sym[k], 4))[0]


def dev(c):
    return hs.hb.dev(c)['answer']


def gun():
    a = dev('gun state')
    return a[5:] if a.startswith('gun: ') else a


def bore(a):
    m = re.search(r'bore \(([-\d.]+) ([-\d.]+) ([-\d.]+)\)', a)
    return [float(x) for x in m.groups()] if m else None


def sim(v):
    return [v[0], v[2], -v[1]]


def log_mark():
    return hs.hb.PORT_LOG.stat().st_size


def log_since(mark, key='[GunFlight]'):
    with open(hs.hb.PORT_LOG, 'rb') as f:
        f.seek(mark)
        return [ln for ln in f.read().decode('utf-8', 'replace').splitlines() if key in ln]


def jerk(d, seconds):
    """The left hand moved by d (world, m) in that long, then held still."""
    p = h.pose('L')
    m = sim(d)
    n = max(2, int(seconds / 0.005))
    for i in range(1, n + 1):
        k = i / n
        h.put('L', [p[0] + m[0] * k, p[1] + m[1] * k, p[2] + m[2] * k, p[3], p[4]])
        time.sleep(seconds / n)


recorder = None
try:
    hs.gf.write_ini(hs.gf.ini_with(s['ini'], {'xr_framegen': '0'}))
    mark = log_mark()
    dev('weapon ' + weapon)
    time.sleep(5)
    h.value('R', 'grip', 1)
    h.glide('R', [0.12, -0.14, -0.36, 0, 0], 0.3)
    h.glide('L', [-0.05, -0.24, -0.40, 0, 0], 0.3)
    hs.pose(s, 0, -10)
    time.sleep(1.0)
    # one shot: a spent shell in the chamber
    h.value('R', 'trigger', 1)
    time.sleep(0.12)
    h.value('R', 'trigger', 0)
    time.sleep(0.6)
    if name:
        hwnd = hs.preview_window(pid)
        recorder = subprocess.Popen([os.environ['CVR_FFMPEG'], '-y', '-hide_banner', '-loglevel', 'error', '-f', 'gdigrab', '-framerate', '60', '-i',
                                     f'hwnd={hwnd}', '-t', '40', '-vf', 'crop=trunc(iw/2)*2:trunc(ih/2)*2', '-c:v', 'libx264', '-preset', 'veryfast',
                                     '-crf', '18', '-pix_fmt', 'yuv420p', str(hs.OUT / f'{name}.mp4')], stdin=subprocess.PIPE)
        time.sleep(0.4)
    best = None
    for z in (-0.50, -0.58, -0.66, -0.74):
        for x in (0.06, 0.12):
            for y in (-0.16, -0.10):
                h.glide('L', [x, y, z, 0, 0], 0.12)
                time.sleep(0.12)
                d = peek('DebugTwoHandDist')
                if d >= 0 and (best is None or d < best[0]):
                    best = (d, [x, y, z])
    step = 0.03
    for _ in range(12):
        d0, at = best
        for k in range(3):
            for sgn in (-1, 1):
                t = list(at)
                t[k] += sgn * step
                h.glide('L', t + [0, 0], 0.08)
                time.sleep(0.1)
                d = peek('DebugTwoHandDist')
                if 0 <= d < best[0]:
                    best = (d, t)
        if best[0] >= d0 - 1e-4:
            step *= 0.5
    h.glide('L', best[1] + [0, 0], 0.1)
    time.sleep(0.2)
    h.value('L', 'grip', 1)
    time.sleep(0.6)
    print('two hands:', peek('TwoHandActive', '<i'))
    h.value('R', 'grip', 0)
    time.sleep(1.0)
    a = gun()
    print('carried  :', a[:70])
    u = bore(a)
    print('bore     :', u)
    time.sleep(0.5)
    a = gun()
    u = bore(a) or u
    m1 = log_mark()
    # the action freed (the trigger), the hand pulled back along the bore sharply, then pushed forward
    h.value('L', 'trigger', 1)
    time.sleep(0.15)
    jerk([-pull * k for k in u], pull_s)
    time.sleep(0.5)
    print('pulled   :', gun()[:60], [ln.split('] ', 1)[1] for ln in log_since(m1) if 'pump' in ln])
    a = gun()
    u = bore(a) or u
    m2 = log_mark()
    jerk([pull * k for k in u], pull_s)
    time.sleep(0.5)
    print('pushed   :', [ln.split('] ', 1)[1] for ln in log_since(m2) if 'pump' in ln])
    h.value('L', 'trigger', 0)
    for ln in log_since(mark):
        if 'struck' not in ln:
            print('  ', ln[:160])
    for ln in log_since(mark, 'Shotgun'):
        print('  ', ln[:160])
finally:
    if recorder:
        recorder.communicate(b'q', timeout=20)
    h.close()
