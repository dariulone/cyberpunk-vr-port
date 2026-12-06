"""A dropped magazine let fall on the back of the left hand (the palm turned down) and on the left forearm.

    py -3.13 -B tools/vr_bench/mag_arm.py [weapon] [video name]

Prints the loose magazine's state as it lands (`hand` the hand it is on, the bits of the parts it touches: 0x20 the
palm's box, 0x40 the forearm; `asleep` at rest there), then turns the hand so it goes off.
"""
import os
import re
import struct
import subprocess
import sys
import time

import hud_session as hs

weapon = sys.argv[1] if len(sys.argv) > 1 else 'Items.Preset_Unity_Default'
name = sys.argv[2] if len(sys.argv) > 2 else None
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


def loose():
    a = dev('magwell state')
    m = re.search(r'dropped\s+(hand \S+ \S+ asleep \S+ v [\d.]+ resting \S+ at \([^)]*\))', a)
    return m.group(1) if m else a.split('dropped')[-1][:80]


def watch(label, n=5):
    out = []
    for _ in range(n):
        out.append(loose())
    print(label)
    for x in out:
        print('   ', x)
    return out


recorder = None
try:
    hs.gf.write_ini(hs.gf.ini_with(s['ini'], {'xr_framegen': '0'}))
    dev('weapon ' + weapon)
    time.sleep(5)
    h.value('R', 'grip', 1)
    h.glide('R', [0.14, 0.0, -0.32, 0, 10], 0.3)
    h.glide('L', [-0.12, -0.22, -0.36, 0, 5], 0.3)
    hs.pose(s, 0, -24)
    time.sleep(1.0)
    if name:
        hwnd = hs.preview_window(pid)
        recorder = subprocess.Popen([os.environ['CVR_FFMPEG'], '-y', '-hide_banner', '-loglevel', 'error', '-f', 'gdigrab', '-framerate', '60', '-i',
                                     f'hwnd={hwnd}', '-t', '40', '-vf', 'crop=trunc(iw/2)*2:trunc(ih/2)*2', '-c:v', 'libx264', '-preset', 'veryfast',
                                     '-crf', '18', '-pix_fmt', 'yuv420p', str(hs.OUT / f'{name}.mp4')], stdin=subprocess.PIPE)
        time.sleep(0.4)
    game.write(pad_at, struct.pack('<I', 0x2000))
    time.sleep(0.15)
    game.write(pad_at, struct.pack('<I', 0))
    time.sleep(0.6)
    # the forearm: the hand out in front, the forearm about level
    h.glide('L', [-0.10, -0.12, -0.42, 0, 0], 0.4)
    time.sleep(0.4)
    print(dev('magwell drop left 0.10 arm'))
    watch('forearm:')
    hs.screenshot('ma_1')
    h.glide('L', [-0.10, -0.30, -0.30, 0, 0], 0.8)
    watch('the arm lowered:', 3)
    h.glide('L', [-0.12, -0.22, -0.36, 0, 5], 0.4)
    # the back of the hand: the palm turned down, flat
    roll(-85, 0.3)
    time.sleep(0.3)
    print(dev('magwell drop left 0.10'))
    a = watch('back of the hand:')
    hs.screenshot('ma_0')
    roll(-30, 0.8)
    watch('the hand tilted:', 3)
finally:
    if recorder:
        recorder.communicate(b'q', timeout=20)
    roll(0)
    h.close()
