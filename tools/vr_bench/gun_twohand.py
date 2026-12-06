"""A rifle held with both hands: the right grip let go, the left hand on the fore-end keeps it; the right grip back on
its grip takes it over again; then both let go of it and it goes home.

    py -3.13 -B tools/vr_bench/gun_twohand.py [weapon] [video name]
"""
import os
import re
import subprocess
import sys
import time

import struct

import hud_session as hs

weapon = sys.argv[1] if len(sys.argv) > 1 else 'Items.Preset_Ajax_Default'
name = sys.argv[2] if len(sys.argv) > 2 else None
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


def phase(a):
    m = re.match(r'(\S+) \(0x[0-9a-f]+\) (\w+)', a)
    return m.group(2) if m else a[:30]


def log_mark():
    return hs.hb.PORT_LOG.stat().st_size


def log_since(mark, key='[GunFlight]'):
    with open(hs.hb.PORT_LOG, 'rb') as f:
        f.seek(mark)
        return [ln for ln in f.read().decode('utf-8', 'replace').splitlines() if key in ln]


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
    if name:
        hwnd = hs.preview_window(pid)
        recorder = subprocess.Popen([os.environ['CVR_FFMPEG'], '-y', '-hide_banner', '-loglevel', 'error', '-f', 'gdigrab', '-framerate', '60', '-i',
                                     f'hwnd={hwnd}', '-t', '40', '-vf', 'crop=trunc(iw/2)*2:trunc(ih/2)*2', '-c:v', 'libx264', '-preset', 'veryfast',
                                     '-crf', '18', '-pix_fmt', 'yuv420p', str(hs.OUT / f'{name}.mp4')], stdin=subprocess.PIPE)
        time.sleep(0.4)
    # the left hand out along the barrel: the place nearest the fore-end's hold (the two-hand module's own distance)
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
    print('fore-end: %.3f m off at %s (radius %.3f)' % (peek('DebugTwoHandDist'), [round(v, 3) for v in best[1]], peek('TwoHandRadius')))
    h.value('L', 'grip', 1)
    time.sleep(0.6)
    print('two hands:', peek('TwoHandActive', '<i'), gun()[:60])
    hs.screenshot('th_0')
    m1 = log_mark()
    h.value('R', 'grip', 0)
    time.sleep(1.0)
    a = gun()
    print('right let go :', phase(a), '|', a[:90])
    hs.screenshot('th_1')
    # the right hand back on the grip takes it over
    h.value('R', 'grip', 1)
    time.sleep(1.0)
    a = gun()
    print('right back on:', phase(a), '|', a[:90])
    hs.screenshot('th_2')
    # the left lets go; the right keeps it
    h.value('L', 'grip', 0)
    time.sleep(0.8)
    a = gun()
    print('left let go  :', phase(a), '|', a[:90])
    time.sleep(0.4)
    for ln in log_since(mark):
        if 'struck' not in ln:
            print('  ', ln[:170])
finally:
    if recorder:
        recorder.communicate(b'q', timeout=20)
    h.close()
