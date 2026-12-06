"""A gun thrown away and another one drawn while it is still in the air: does the new one stay in the hand once the first
has come home?

    py -3.13 -B tools/vr_bench/swap_in_flight.py [rounds]

Each round: A given, the grip held, A thrown far; B given `wait` s later (A still flying or on its way home), then B is
looked at until well after A's "home" line. Control: the same with A not thrown. What counts is B's rounds read from the
weapon in the hand (None: nothing is in it) and its name, before and after that line.
"""
import re
import sys
import time

import hud_session as hs

rounds = int(sys.argv[1]) if len(sys.argv) > 1 else 3
A, B = 'Items.Preset_Unity_Default', 'Items.Preset_Ajax_Default'
s = hs.load()


def dev(c):
    return hs.hb.dev(c)['answer']


def in_hand():
    m = re.search(r'(?<!loose) rounds (Some\(\d+\)|None)', dev('magwell state'))
    return m.group(1) if m else '?'


def log_since(mark):
    with open(hs.hb.PORT_LOG, 'rb') as f:
        f.seek(mark)
        return [x for x in f.read().decode('utf-8', 'replace').splitlines() if '[GunFlight]' in x and 'struck' not in x]


hs.gf.write_ini(hs.gf.ini_with(s['ini'], {'xr_framegen': '0'}))
for thrown, wait in [(False, 0.6), (True, 0.6), (True, 1.6), (True, 2.6)]:
    kept = []
    for k in range(rounds):
        h = hs.Hands(s['pid'])
        try:
            dev('weapon ' + A)
            time.sleep(5)
            h.value('R', 'grip', 1)
            h.glide('R', [0.12, -0.10, -0.38, 0, 10], 0.3)
            time.sleep(0.8)
            a = in_hand()
            mark = hs.hb.PORT_LOG.stat().st_size
            if thrown:
                dev('gun toss 0.3 3.0 2.0 0 6 2')
            time.sleep(wait)
            dev('weapon ' + B)
            seen = []
            t0 = time.time()
            while time.time() - t0 < 9:
                seen.append(in_hand())
                time.sleep(0.3)
            home = [x for x in log_since(mark) if '] home:' in x]
            kept.append(seen[-1] != 'None' and seen[-1] != a)
            print('thrown' if thrown else 'control', f'wait {wait}: A {a}, B seen', ' '.join(dict.fromkeys(seen)), '-> last', seen[-1], '| home lines', len(home), flush=True)
        finally:
            h.close()
        time.sleep(6)
    print('   B kept', sum(kept), 'of', len(kept), flush=True)
