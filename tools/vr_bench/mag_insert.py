"""The magazine pulled out of the well and put back by the hand, the simulator's hand led by what `magwell state` says it lacks.

    py -3.13 -B tools/vr_bench/mag_insert.py [weapon] [n] [yaw pitch] [off_mm]

The hand's turn on the way back and a sideways miss. The session (hud_session.py start) must be running.
"""
import re
import sys
import time

import hud_session as hs

weapon = sys.argv[1] if len(sys.argv) > 1 else 'Items.Preset_Unity_Default'
n = int(sys.argv[2]) if len(sys.argv) > 2 else 2
turn = (float(sys.argv[3]), float(sys.argv[4])) if len(sys.argv) > 4 else (0.0, 60.0)
miss = float(sys.argv[5]) / 1000 if len(sys.argv) > 5 else 0.0
s = hs.load()
h = hs.Hands(s['pid'])


def dev(c):
    return hs.hb.dev(c)['answer']


def state():
    a = dev('magwell state')
    m = re.search(r'need Some\(\(\[([^\]]+)\], \[([^\]]+)\]\)\)', a)
    need = axis = None
    if m:
        need = [float(x) for x in m.group(1).split(',')]
        axis = [float(x) for x in m.group(2).split(',')]
    return a.replace('magwell: ', ''), need, axis


def sim(v):
    # model space (x right, y ahead, z up) to the simulator's (x right, y up, z back)
    return [v[0], v[2], -v[1]]


try:
    dev('weapon ' + weapon)
    time.sleep(5)
    h.value('R', 'grip', 1)
    h.glide('R', [0.06, -0.10, -0.28, 0, 10], 0.3)
    h.glide('L', [0.07, -0.30, -0.27, 0, 60], 0.3)
    hs.pose(s, 0, -30)
    time.sleep(1.2)
    for k in range(n):
        dev('magwell 50')
        time.sleep(1.0)
        h.glide('L', [0.07, -0.25, -0.27, 0, 60], 0.3)
        time.sleep(0.4)
        h.value('L', 'grip', 1)
        time.sleep(0.4)
        h.glide('L', [0.07, -0.42, -0.27, 0, 60], 0.5)
        time.sleep(0.5)
        h.glide('L', [0.07, -0.42, -0.27, *turn], 0.2)
        time.sleep(0.4)
        a, need, axis = state()
        print(k, 'pulled:', a)
        if not need:
            h.value('L', 'grip', 0)
            time.sleep(1.5)
            dev('weapon ' + weapon)
            time.sleep(4)
            continue
        # under the well, 14 cm down its axis
        for _ in range(3):
            p = h.pose('L')
            d = sim([need[i] + axis[i] * 0.14 + (miss if i == 0 else 0) for i in range(3)])
            h.glide('L', [p[0] + d[0], p[1] + d[1], p[2] + d[2], *turn], 0.3)
            time.sleep(0.3)
            a, need, axis = state()
            if not need:
                break
        print(k, 'under :', a)
        if need:
            p = h.pose('L')
            d = sim([need[i] - axis[i] * 0.01 + (miss if i == 0 else 0) for i in range(3)])
            h.glide('L', [p[0] + d[0], p[1] + d[1], p[2] + d[2], *turn], 0.45)
            time.sleep(0.3)
            a, need, axis = state()
            print(k, 'pushed:', a, '|', need and round(sum(x * x for x in need) ** 0.5 * 1000), 'mm off')
        h.value('L', 'grip', 0)
        time.sleep(0.3)
        h.glide('L', [0.07, -0.42, -0.27, 0, 60], 0.3)
        time.sleep(1.2)
        print(k, 'let go:', state()[0])
finally:
    h.close()
