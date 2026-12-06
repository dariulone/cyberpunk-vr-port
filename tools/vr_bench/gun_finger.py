"""The user's scenario: the left hand holds the pistol by its slide, the right index finger goes into the trigger guard, the left lets
go, the right hand twirls. The simulator's right hand led by `gun guard`.

    py -3.13 -B tools/vr_bench/gun_finger.py [video name] [circle radius m] [circles a second] [wrist]

`wrist`: the twirl by the wrist instead -- the controller stays where it is and turns in a cone about the finger (its yaw
and pitch swung a quarter turn apart), the radius read as the cone's half angle in degrees.

The left hand's hold is the development catch (it brings the gun); CVR_FFMPEG records. `gun state` counts the turns.
"""
import math
import os
import re
import struct
import subprocess
import sys
import time

sys.path[:0] = [r'X:\CyberpunkVRPort\tools\vr_bench']
import hud_session as hs

name = sys.argv[1] if len(sys.argv) > 1 else 'finger'
s = hs.load()
pid = s['pid']
h = hs.Hands(pid)
game = hs.vb.Game(pid, symbols=['CyberpunkVR_RuntimeDiagnostics'])
roll_at = hs.symbol(pid, 'CyberpunkVR_SimGripRollDeg')


def dev(c):
    return hs.hb.dev(c)['answer']


def roll(side, to, seconds=0.0):
    at = roll_at + (0 if side == 'L' else 4)
    was = struct.unpack('<f', game.read(at, 4))[0]
    n = max(1, int(seconds / 0.01))
    for i in range(1, n + 1):
        game.write(at, struct.pack('<f', was + (to - was) * i / n))
        if n > 1:
            time.sleep(0.01)


def guard():
    a = dev('gun guard right')
    d, f, x = (list(map(float, m.split(','))) for m in re.findall(r'\[([^\]]+)\]', a)[:3])
    return a, d, f, x


def rec(path):
    hwnd = hs.preview_window(pid)
    return subprocess.Popen([os.environ['CVR_FFMPEG'], '-y', '-hide_banner', '-loglevel', 'error', '-f', 'gdigrab', '-framerate', '60', '-i', f'hwnd={hwnd}',
                             '-t', '60', '-vf', 'crop=trunc(iw/2)*2:trunc(ih/2)*2', '-c:v', 'libx264', '-preset', 'veryfast', '-crf', '18', '-pix_fmt',
                             'yuv420p', str(path)], stdin=subprocess.PIPE)


recorder = None
try:
    hs.gf.write_ini(hs.gf.ini_with(s['ini'], {'xr_framegen': '0'}))
    time.sleep(1.2)
    dev('weapon Items.Preset_Unity_Default')
    time.sleep(4)
    h.value('R', 'grip', 1)
    h.glide('R', [0.15, -0.16, -0.34, 60, 20], 0.3)
    h.glide('L', [-0.18, -0.16, -0.36, -20, 10], 0.3)
    hs.pose(s, 0, -18)
    time.sleep(1.2)
    # the left hand takes it by the slide
    dev('gun mode 0')
    h.value('R', 'grip', 0)
    time.sleep(0.2)
    dev('gun toss 0 0 0.5')
    dev('gun catch left slide overhand')
    h.value('L', 'grip', 1)
    time.sleep(0.3)
    dev('gun mode 1')
    # the gun brought level before the right hand: its side to the right
    h.glide('L', [-0.12, -0.12, -0.36, -60, 5], 0.5)
    time.sleep(0.4)
    a, d, f, x = guard()
    print(a)
    # the gun's side to the right, level: the left wrist turned until it is
    best = None
    for pit in (10, 40, -20):
        for ro in (0, -45, 45, -80, 80):
            for ya in (-20, -60):
                h.glide('L', [-0.12, -0.12, -0.36, ya, pit], 0.1)
                roll('L', ro)
                time.sleep(0.12)
                a, d, f, x = guard()
                q = abs(x[0]) - 1.5 * abs(x[2])
                if best is None or q > best[0]:
                    best = (q, ya, pit, ro)
        if best[0] > 0.8:
            break
    print('best', best)
    h.glide('L', [-0.12, -0.12, -0.36, best[1], best[2]], 0.3)
    roll('L', best[3], 0.3)
    time.sleep(0.5)
    a, d, f, x = guard()
    print(a)
    # the right hand: its finger along the guard's axis, from the right
    yaw, pitch = 60.0, 20.0
    for _ in range(4):
        # turn the hand so that the finger lies along -axis (it comes from the right)
        want = [-v for v in x] if x[0] > 0 else x
        dy = math.degrees(math.atan2(want[0], want[1]) - math.atan2(f[0], f[1]))
        dp = math.degrees(math.asin(max(-1, min(1, want[2]))) - math.asin(max(-1, min(1, f[2]))))
        dy = (dy + 180) % 360 - 180
        yaw -= dy
        pitch += dp
        p = h.pose('R')
        h.glide('R', [p[0], p[1], p[2], yaw, max(-60, min(60, pitch))], 0.25)
        time.sleep(0.25)
        a, d, f, x = guard()
        print('turn', a, '| hand', [round(v, 2) for v in h.pose('R')])
        if abs(dy) < 3 and abs(dp) < 3:
            break
    recorder = rec(hs.OUT / f'{name}.mp4')
    time.sleep(0.6)
    # beside the guard, then in along the finger
    for out in (0.10, 0.10, 0.0, 0.0, 0.0):
        p = h.pose('R')
        t = [d[k] - f[k] * out for k in range(3)]
        h.glide('R', [p[0] + t[0], p[1] + t[2], p[2] - t[1], p[3], p[4]], 0.45)
        time.sleep(0.25)
        a, d, f, x = guard()
        print('in', out, a)
    hs.screenshot('fg_0')
    time.sleep(0.5)
    h.value('L', 'grip', 0)
    time.sleep(0.05)
    h.glide('L', [-0.40, 0.0, -0.30, best[1], best[2]], 0.18)
    h.glide('L', [-0.45, -0.4, -0.1, 0, 0], 0.4)
    time.sleep(0.3)
    print(dev('gun state'))
    hs.screenshot('fg_1')
    time.sleep(0.6)
    print(dev('gun state'))
    # twirl: the wrist in small circles in the gun's plane (across the finger), quickening
    p = h.pose('R')
    hx, hy = f[1], -f[0]
    n = math.hypot(hx, hy) or 1
    t0 = time.perf_counter()
    ang, last = 0.0, t0
    wrist = len(sys.argv) > 4 and sys.argv[4] == 'wrist'
    while time.perf_counter() - t0 < 4.0:
        now = time.perf_counter()
        t = now - t0
        r = float(sys.argv[2] if len(sys.argv) > 2 else 0.04) * min(1.0, t / 0.25)
        ang += 2 * math.pi * (2.0 + min(1.0, t / 0.8) * (float(sys.argv[3] if len(sys.argv) > 3 else 4.0) - 2.0)) * (now - last)
        last = now
        c, sn = math.cos(ang) - 1, math.sin(ang)
        if wrist:
            h.put('R', [p[0], p[1], p[2], p[3] + r * c, p[4] + r * sn])
        else:
            dx, dy, dz = r * c * hx / n, r * c * hy / n, r * sn
            h.put('R', [p[0] + dx, p[1] + dz, p[2] - dy, p[3], p[4]])
        time.sleep(0.002)
        if 1.9 < t < 1.93:
            hs.screenshot('fg_t')
    h.glide('R', p, 0.35)
    print(dev('gun state'))
    hs.screenshot('fg_2')
    time.sleep(1.2)
    print(dev('gun state'))
    h.value('R', 'grip', 1)
    time.sleep(0.8)
    print(dev('gun state'))
    hs.screenshot('fg_3')
finally:
    if recorder:
        recorder.communicate(b'q', timeout=20)
    roll('L', 0)
    roll('R', 0)
    h.close()
