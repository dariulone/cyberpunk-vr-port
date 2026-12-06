"""Why a second test in one game session fails: the same steps over and over in ONE session, the right grip's way to the
port printed at each -- what the test wrote, what the port's shared slot 49 and the flight see, the last reason logged.

    py -3.13 -B tools/vr_bench/second_run.py <what> <times>      what: idle | weapon | throw

idle: only the grip closed and opened, no weapon (does it die by itself with time?); weapon: a weapon given, the grip
held, the controllers reset with the gun in the hand (as every test ends); throw: as `weapon`, the gun tossed away and
home before the reset. The session's age in seconds stands by each line, so time and what was done can be told apart.
"""
import re
import sys
import time

import hud_session as hs

what, times = sys.argv[1], int(sys.argv[2])
s = hs.load()
t0 = time.time()


def dev(c):
    return hs.hb.dev(c)['answer']


def flight():
    a = dev('gun state')
    return a[5:] if a.startswith('gun: ') else a


def log_tail(mark):
    with open(hs.hb.PORT_LOG, 'rb') as f:
        f.seek(mark)
        t = f.read().decode('utf-8', 'replace')
    keys = ('right grip published', 'capture', 'scene', 'menu:', '[VRMenu]', 'braindance', 'ladder')
    return [x[:120] for x in t.splitlines() if any(k in x for k in keys)][-4:]


guns = ['Items.Preset_Unity_Default', 'Items.Preset_Ajax_Default', 'Items.Preset_Lexington_Default', 'Items.Preset_Copperhead_Default']
for k in range(times):
    h = hs.Hands(s['pid'])
    mark = hs.hb.PORT_LOG.stat().st_size
    try:
        if what != 'idle':
            dev('weapon ' + guns[k % len(guns)])
            time.sleep(5)
        h.value('R', 'grip', 1)
        h.glide('R', [0.12, -0.10, -0.38, 0, 10], 0.3)
        time.sleep(0.8)
        a = flight()
        mag = dev('magwell state')
        ok = '[false, true]' in a
        if what == 'idle' and ok and k % 15:
            continue
        print('ok  ' if ok else 'DEAD', f'run {k + 1}, {time.time() - t0:4.0f} s: grip written 1 ->', a[:62], '| rounds', (re.search(r'(?<!loose) rounds (Some.\d+.|None)', mag) or [0, '?'])[1], flush=True)
        if what == 'throw' and a.startswith('in hand'):
            dev('gun toss 0.3 3.0 2.0 0 6 2')
            time.sleep(5)
            print('    thrown ->', flight()[:62], flush=True)
        for x in log_tail(mark):
            print('      ', x)
        if what != 'idle':
            hs.screenshot(f'sr_{what}_{k + 1}')
    finally:
        h.close()
    time.sleep(2)
    if what != 'idle':
        print('    after the reset ->', flight()[:62], flush=True)
