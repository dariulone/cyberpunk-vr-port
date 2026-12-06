"""The magazine let out of the gun (a press of B) onto the open left palm held under it; carried, then the palm turned over.

    py -3.13 -B tools/vr_bench/mag_palm.py [weapon] [video name] [palm's drop under the base, m]

The simulator's left hand is led by `gun guard left` (the way from its index finger to the trigger guard). CVR_FFMPEG records.
"""
import re
import os
import struct
import subprocess
import sys
import time

import hud_session as hs

weapon = sys.argv[1] if len(sys.argv) > 1 else 'Items.Preset_Unity_Default'
name = sys.argv[2] if len(sys.argv) > 2 else 'mag_palm'
under = float(sys.argv[3]) if len(sys.argv) > 3 else 0.10
s = hs.load()
pid = s['pid']
h = hs.Hands(pid)
game = hs.vb.Game(pid, symbols=['CyberpunkVR_RuntimeDiagnostics'])
roll_at = hs.symbol(pid, 'CyberpunkVR_SimGripRollDeg')
pad_at = hs.symbol(pid, 'CyberpunkVR_TestPadButtons')


def dev(c):
    return hs.hb.dev(c)['answer']


def roll(to, seconds=0.0):
    was = struct.unpack('<f', game.read(roll_at, 4))[0]
    n = max(1, int(seconds / 0.01))
    for i in range(1, n + 1):
        game.write(roll_at, struct.pack('<f', was + (to - was) * i / n))
        if n > 1:
            time.sleep(0.01)


def state(label):
    a = dev('magwell state')
    print(label, re.sub(r'.*dropped', 'dropped', a))


recorder = None
try:
    hs.gf.write_ini(hs.gf.ini_with(s['ini'], {'xr_framegen': '0'}))
    dev('weapon ' + weapon)
    time.sleep(5)
    h.value('R', 'grip', 1)
    h.glide('R', [0.02, -0.02, -0.32, 0, 10], 0.3)
    h.glide('L', [-0.05, -0.30, -0.25, 0, 5], 0.3)
    roll(float(sys.argv[4]) if len(sys.argv) > 4 else 95)
    hs.pose(s, 0, -24)
    time.sleep(1.0)
    # the magazine's base is some 10 cm behind the guard and 10 under it; it falls back as it falls, some 12 cm of the hand
    for _ in range(3):
        a = ''
        while '[' not in a:
            a = dev('gun guard left')
        d = list(map(float, re.search(r'\[([^\]]+)\]', a).group(1).split(',')))
        t = [d[0] - 0.028, d[1] - 0.10 - 0.07, d[2] - 0.10 - under]
        p = h.pose('L')
        h.glide('L', [p[0] + t[0], p[1] + t[2], p[2] - t[1], p[3], p[4]], 0.3)
        time.sleep(0.3)
    print('left', t)
    hwnd = hs.preview_window(pid)
    recorder = subprocess.Popen([os.environ['CVR_FFMPEG'], '-y', '-hide_banner', '-loglevel', 'error', '-f', 'gdigrab', '-framerate', '60', '-i', f'hwnd={hwnd}',
                                 '-t', '60', '-vf', 'crop=trunc(iw/2)*2:trunc(ih/2)*2', '-c:v', 'libx264', '-preset', 'veryfast', '-crf', '18', '-pix_fmt',
                                 'yuv420p', str(hs.OUT / f'{name}.mp4')], stdin=subprocess.PIPE)
    time.sleep(0.6)
    hs.screenshot('mp_0')
    game.write(pad_at, struct.pack('<I', 0x2000))
    time.sleep(0.15)
    game.write(pad_at, struct.pack('<I', 0))
    time.sleep(0.8)
    state('fallen :')
    hs.screenshot('mp_1')
    time.sleep(3.5)
    state('later  :')
    p = h.pose('L')
    h.glide('L', [p[0] - 0.08, p[1] - 0.02, p[2] - 0.06, p[3], p[4]], 0.7)
    time.sleep(0.4)
    state('carried:')
    hs.screenshot('mp_2')
    roll(-20, 1.0)
    time.sleep(0.5)
    state('turned :')
    hs.screenshot('mp_3')
    time.sleep(0.6)
finally:
    if recorder:
        recorder.communicate(b'q', timeout=20)
    roll(0)
    h.close()
