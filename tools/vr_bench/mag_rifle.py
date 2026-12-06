"""A rifle's magazine the hand pulls (handPull, the left trigger its release): pulled out by the left hand, let fall,
let fall again over the palm and caught by the grip with its rounds, and put back.

    py -3.13 -B tools/vr_bench/mag_rifle.py [weapon] [shots] [video name]

The left hand is led by `magwell state` need (the seated magazine's hold while it is in, the well while it is held).
"""
import os
import re
import struct
import subprocess
import sys
import time

import hud_session as hs

# --button: the release is the B button (held while the hand takes it), not the left trigger
button = '--button' in sys.argv
argv = [a for a in sys.argv if a != '--button']
weapon = argv[1] if len(argv) > 1 else 'Items.Preset_Ajax_Default'
shots = int(argv[2]) if len(argv) > 2 else 4
name = argv[3] if len(argv) > 3 else None
s = hs.load()
pid = s['pid']
h = hs.Hands(pid)
game = hs.vb.Game(pid, symbols=['CyberpunkVR_RuntimeDiagnostics'])
roll_at = hs.symbol(pid, 'CyberpunkVR_SimGripRollDeg')
pad_at = hs.symbol(pid, 'CyberpunkVR_TestPadButtons')


def release(on):
    if button:
        game.write(pad_at, struct.pack('<I', 0x2000 if on else 0))
    else:
        h.value('L', 'trigger', 1 if on else 0)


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
    return a, short[:150], need, axis


def sim(v):
    return [v[0], v[2], -v[1]]


def field(a, key):
    m = re.search(key + r' (Some\((\d+)\)|None)', a)
    return int(m.group(2)) if m and m.group(2) else None


def lead(extra=0.0, steps=3, t=0.3):
    """The left hand moved by `need` (plus `extra` m along the well's axis), a few times over."""
    a, short, need, axis = state()
    for _ in range(steps):
        if not need:
            break
        p = h.pose('L')
        d = sim([need[i] + axis[i] * extra for i in range(3)])
        h.glide('L', [p[0] + d[0], p[1] + d[1], p[2] + d[2], p[3], p[4]], t)
        time.sleep(0.25)
        a, short, need, axis = state()
    return a, short, need, axis


recorder = None
try:
    hs.gf.write_ini(hs.gf.ini_with(s['ini'], {'xr_framegen': '0'}))
    dev('weapon ' + weapon)
    time.sleep(5)
    h.value('R', 'grip', 1)
    h.glide('R', [0.14, -0.12, -0.40, 0, 10], 0.3)
    h.glide('L', [-0.02, -0.30, -0.42, 0, 40], 0.3)
    hs.pose(s, 0, -20)
    time.sleep(1.0)
    for _ in range(shots):
        h.value('R', 'trigger', 1)
        time.sleep(0.1)
        h.value('R', 'trigger', 0)
        time.sleep(0.25)
    time.sleep(0.6)
    a, short, _, _ = state()
    before = field(a, 'rounds')
    print('in the gun:', before)
    if name:
        hwnd = hs.preview_window(pid)
        recorder = subprocess.Popen([os.environ['CVR_FFMPEG'], '-y', '-hide_banner', '-loglevel', 'error', '-f', 'gdigrab', '-framerate', '60', '-i',
                                     f'hwnd={hwnd}', '-t', '60', '-vf', 'crop=trunc(iw/2)*2:trunc(ih/2)*2', '-c:v', 'libx264', '-preset', 'veryfast',
                                     '-crf', '18', '-pix_fmt', 'yuv420p', str(hs.OUT / f'{name}.mp4')], stdin=subprocess.PIPE)
        time.sleep(0.4)
    # to the magazine, the left trigger (the release) and the grip on it
    a, short, need, axis = lead(0.0, 4)
    print('at it  :', short, 'need', None if not need else [round(x, 3) for x in need])
    release(True)
    time.sleep(0.15)
    h.value('L', 'grip', 1)
    time.sleep(0.35)
    a, short, need, axis = state()
    print('gripped:', short)
    hs.screenshot('mr_0')
    # out along the well
    if axis:
        p = h.pose('L')
        d = sim([axis[i] * 0.16 for i in range(3)])
        h.glide('L', [p[0] + d[0], p[1] + d[1], p[2] + d[2], p[3], p[4]], 0.4)
    time.sleep(0.4)
    release(False)
    a, short, _, _ = state()
    print('pulled :', short)
    hs.screenshot('mr_1')
    h.value('L', 'grip', 0)
    time.sleep(0.5)
    a, short, _, _ = state()
    print('let go :', short[:60], '| loose rounds', field(a, 'loose rounds'), '| dropped', a.split('dropped')[-1])
    # laid on the open palm (held level, under the gun as the pistol's test has it), taken back
    h.glide('L', [-0.10, -0.24, -0.34, 0, 5], 0.4)
    roll(95, 0.3)
    time.sleep(0.4)
    # a curved rifle magazine laid on its side over a flat palm tips over and slides off it (the frames show it): it is
    # caught on the way down instead, the grip closed as it is let fall over the palm
    print(dev('magwell drop left 0.25'))
    h.value('L', 'grip', 1)
    time.sleep(0.6)
    a, short, need, axis = state()
    print('taken  :', short, '| carried', field(a, 'carried'))
    hs.screenshot('mr_2')
    roll(0, 0.4)
    a, short, need, axis = lead(0.14, 3)
    if need:
        p = h.pose('L')
        d = sim([need[i] - axis[i] * 0.01 for i in range(3)])
        h.glide('L', [p[0] + d[0], p[1] + d[1], p[2] + d[2], p[3], p[4]], 0.45)
        time.sleep(0.3)
    h.value('L', 'grip', 0)
    time.sleep(1.0)
    a, short, _, _ = state()
    print('put back:', short)
    hs.screenshot('mr_3')
    print('rounds before', before, 'after', field(a, 'rounds'), 'pending', field(a, 'pending'))
finally:
    if recorder:
        recorder.communicate(b'q', timeout=20)
    roll(0)
    h.close()
