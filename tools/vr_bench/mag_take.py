"""A part-spent magazine let out of the gun, laid on the open left palm, taken by the grip and put back: its rounds go with it.

    py -3.13 -B tools/vr_bench/mag_take.py [weapon] [shots] [video name] [height over the palm, m] [air]

The magazine is laid over the palm by `magwell drop` (a development command); the hand is then led by `magwell state` need.
`air`: the grip is closed as the magazine is let fall over the palm, so it is caught on the way down.
"""
import os
import re
import struct
import subprocess
import sys
import time

import hud_session as hs

left = '--left' in sys.argv
argv = [a for a in sys.argv if a != '--left']
weapon = argv[1] if len(argv) > 1 else 'Items.Preset_Unity_Default'
shots = int(argv[2]) if len(argv) > 2 else 3
name = argv[3] if len(argv) > 3 else 'mag_take'
height = float(argv[4]) if len(argv) > 4 else 0.12
air = len(argv) > 5 and argv[5] == 'air'
# --left: a left-hander, the gun in the left hand, the right one free (the poses mirrored in x)
D, O = ('L', 'R') if left else ('R', 'L')
mx = -1.0 if left else 1.0
s = hs.load()
pid = s['pid']
h = hs.Hands(pid)
game = hs.vb.Game(pid, symbols=['CyberpunkVR_RuntimeDiagnostics'])
roll_at = hs.symbol(pid, 'CyberpunkVR_SimGripRollDeg') + (4 if O == 'R' else 0)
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


def state():
    a = dev('magwell state')
    m = re.search(r'need Some\(\(\[([^\]]+)\], \[([^\]]+)\]\)\)', a)
    need = axis = None
    if m:
        need = [float(x) for x in m.group(1).split(',')]
        axis = [float(x) for x in m.group(2).split(',')]
    short = re.sub(r' (armed|in_well|depth|out|off|magnet|well|need) [^ ]+( [^ ]+)?', '', a.replace('magwell: ', ''))
    return a, short, need, axis


def sim(v):
    return [v[0], v[2], -v[1]]


def field(a, key):
    m = re.search(key + r' (Some\((\d+)\)|None)', a)
    return int(m.group(2)) if m and m.group(2) else None


recorder = None
try:
    hs.gf.write_ini(hs.gf.ini_with(s['ini'], {'xr_framegen': '0'}))
    print(dev('hand ' + ('left' if left else 'right')))
    dev('weapon ' + weapon)
    time.sleep(5)
    h.value(D, 'grip', 1)
    h.glide(D, [0.12 * mx, -0.02, -0.32, 0, 10], 0.3)
    h.glide(O, [-0.10 * mx, -0.24, -0.34, 0, 5], 0.3)
    roll(95 * mx)
    hs.pose(s, 0, -24)
    time.sleep(1.0)
    for _ in range(shots):
        h.value(D, 'trigger', 1)
        time.sleep(0.12)
        h.value(D, 'trigger', 0)
        time.sleep(0.45)
    time.sleep(0.6)
    a = state()[0]
    before = field(a, 'rounds')
    print('in the gun:', before)
    hwnd = hs.preview_window(pid)
    recorder = subprocess.Popen([os.environ['CVR_FFMPEG'], '-y', '-hide_banner', '-loglevel', 'error', '-f', 'gdigrab', '-framerate', '60', '-i', f'hwnd={hwnd}',
                                 '-t', '60', '-vf', 'crop=trunc(iw/2)*2:trunc(ih/2)*2', '-c:v', 'libx264', '-preset', 'veryfast', '-crf', '18', '-pix_fmt',
                                 'yuv420p', str(hs.OUT / f'{name}.mp4')], stdin=subprocess.PIPE)
    time.sleep(0.4)
    if left:
        # the release unlocked by the development command, 70 mm down the well: it runs out by itself
        print(dev('magwell 70'))
        time.sleep(0.6)
    else:
        game.write(pad_at, struct.pack('<I', 0x2000))
        time.sleep(0.15)
        game.write(pad_at, struct.pack('<I', 0))
    print(dev(f'magwell drop {"right" if left else "left"} {height}'))
    if air:
        h.value(O, 'grip', 1)
        for i in range(8):
            time.sleep(0.05)
            a, short, _, _ = state()
            print(f'{0.05 * (i + 1):.2f} s :', short[:90])
            if short.startswith('hand'):
                break
        hs.screenshot('mt_0')
    else:
        time.sleep(1.5)
        a, short, _, _ = state()
        print('lying  :', short)
        hs.screenshot('mt_0')
        h.value(O, 'grip', 1)
    time.sleep(0.4)
    a, short, need, axis = state()
    print('taken  :', short)
    hs.screenshot('mt_1')
    roll(0, 0.4)
    h.glide(O, [0.07 * mx, -0.42, -0.27, 0, 60], 0.6)
    time.sleep(0.4)
    a, short, need, axis = state()
    for _ in range(3):
        if not need:
            break
        p = h.pose(O)
        d = sim([need[i] + axis[i] * 0.14 for i in range(3)])
        h.glide(O, [p[0] + d[0], p[1] + d[1], p[2] + d[2], 0, 60], 0.3)
        time.sleep(0.3)
        a, short, need, axis = state()
    hs.screenshot('mt_2')
    if need:
        p = h.pose(O)
        d = sim([need[i] - axis[i] * 0.01 for i in range(3)])
        h.glide(O, [p[0] + d[0], p[1] + d[1], p[2] + d[2], 0, 60], 0.45)
        time.sleep(0.3)
    h.value(O, 'grip', 0)
    h.glide(O, [0.07 * mx, -0.42, -0.27, 0, 60], 0.3)
    time.sleep(1.0)
    a, short, _, _ = state()
    after = field(a, 'rounds')
    print('put back:', short)
    hs.screenshot('mt_3')
    print('rounds before', before, 'after', after, 'pending', field(a, 'pending'))
    # the slide released (R3, the right stick's click): the pending rounds into the gun
    game.write(pad_at, struct.pack('<I', 0x0040 if left else 0x0080))
    time.sleep(0.12)
    game.write(pad_at, struct.pack('<I', 0))
    time.sleep(0.8)
    a = state()[0]
    print('slide released: rounds', field(a, 'rounds'), 'pending', field(a, 'pending'))
finally:
    if recorder:
        recorder.communicate(b'q', timeout=20)
    roll(0)
    h.close()
    if left:
        dev('hand right')
