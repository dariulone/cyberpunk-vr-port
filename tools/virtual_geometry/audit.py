"""audit.py -- the GPU's table of mode 7's scene against the registry it is written from, in the running game.

    py -3.13 -B tools/virtual_geometry/audit.py [--seconds 60] [--faults 5] [--out FILE]

The head turns so that chunks come and go. First every slot is read back and compared again and again (rust/.../groups/
audit.rs): none may be other than it has to be. Then a chunk that is new to the table is not written, in one new district after another,
until --faults of those rows were in a draw: the GPU has to notice it by the slot's generation, no more groups may be made
until an audit that began after that is clean, the lost row has to be found and written again, and the groups have to come
back. (A chunk may be new to the table and in no draw: its groups went back to the engine. Such tries are told and prove
nothing.) Exit code 1: any of it did not happen."""
import argparse
import json
import sys
import threading
import time

import prove_groups
import session
import tour

AUDIT = session.full('VirtualGeometryGroupAudit')
NAMES = 'all_the_time audits compared differ doubted whole_again last_compared last_slot'.split()
FORGET = 512
PLACES = 'kabuki', 'japantown', 'lizzies'
# (nowhere else: a chunk is new once)
FRESH = 'glen', 'vista', 'arroyo', 'rancho', 'pacifica', 'dogtown', 'badlands', 'raffen'


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--seconds', type=float, default=60)
    p.add_argument('--faults', type=int, default=5)
    p.add_argument('--trees', type=int, default=23)
    p.add_argument('--out')
    a = p.parse_args()
    g = session.game()
    was = {n: g.u32(session.full('VirtualGeometry' + n)) for n in ('Mode', 'GroupTrees')}
    read = lambda: {n: g.u64(AUDIT, i) for i, n in enumerate(NAMES)}  # noqa: E731
    # commands the GPU made, of them stale; slots written
    counts = lambda: dict(commands=g.u64('CyberpunkVR_VirtualGeometryGroupStats', 16), stale=g.u64('CyberpunkVR_VirtualGeometryGroupStats', 17), written=g.u64('CyberpunkVR_VirtualGeometryGroupStats', 30))  # noqa: E731
    rows, ok = [], True

    def say(name, good, **more):
        nonlocal ok
        ok &= good
        rows.append(dict(name=name, ok=good, **more))
        print(json.dumps(rows[-1]), flush=True)
        if a.out:
            with open(a.out, 'a', encoding='utf-8') as f:
                f.write(json.dumps(rows[-1]) + '\n')
    over = threading.Event()
    turning = threading.Thread(target=prove_groups.turn, args=(over,))
    try:
        g.set32(session.full('VirtualGeometryGroupTrees'), a.trees)
        g.set32(session.full('VirtualGeometryMode'), 7)
        turning.start()
        time.sleep(15)
        tour.devgame.cmd('god')
        g.set32(AUDIT, 1)
        first, c0 = read(), counts()
        for place in PLACES[:max(1, int(a.seconds // 20))]:
            tour.land(tour.PLACES[place], 6)
            time.sleep(14)
        last, c1 = read(), counts()
        d = {n: last[n] - first[n] for n in NAMES[1:6]}
        say('audited all the time', d['audits'] > a.seconds and d['compared'] > 0 and d['differ'] == d['doubted'] == 0, **d, slots=last['last_compared'], written=c1['written'] - c0['written'], stale=c1['stale'] - c0['stale'])
        g.set32(AUDIT, 0)
        noticed, tries, fault = 0, 0, session.full('VirtualGeometryGroupFault')
        for i in range(3 * len(FRESH)):
            if noticed == a.faults:
                break
            place = FRESH[i // 3]
            time.sleep(3)
            before, c0, tries = read(), counts(), tries + 1
            g.set32(fault, FORGET)
            tour.land(tour.PLACES[place], 6)  # (where the head has looked all round for a minute nothing is new)
            end = time.monotonic() + 40
            while time.monotonic() < end and g.u32(fault) & FORGET:
                time.sleep(.02)
            if g.u32(fault) & FORGET:
                g.set32(fault, 0)
                say(f'try {tries}, {place}: no chunk was new', True, lost=0)
                continue
            end = time.monotonic() + 10
            while time.monotonic() < end and counts()['stale'] == c0['stale']:
                time.sleep(.02)
            if counts()['stale'] == c0['stale']:
                # the row is of a chunk no group has drawn since: only an audit can see it, if the slot still stands for anything
                g.set32(AUDIT, 1)
                time.sleep(4)
                g.set32(AUDIT, 0)
                end = time.monotonic() + 20
                while time.monotonic() < end and read()['whole_again'] - before['whole_again'] != read()['doubted'] - before['doubted']:
                    time.sleep(.02)
                d = {n: read()[n] - before[n] for n in NAMES[1:6]}
                say(f'try {tries}, {place}: the row lost was in no draw', d['audits'] > 0 and d['whole_again'] == d['doubted'], lost=1, **d)
                continue
            end = time.monotonic() + 60
            while time.monotonic() < end and not (read()['whole_again'] > before['whole_again']):
                time.sleep(.02)
            after = read()
            c1, back = counts(), time.monotonic()
            # (a district that is loading draws nothing for a while, with groups or without)
            while time.monotonic() < back + 40 and counts()['commands'] < c1['commands'] + 5000:
                time.sleep(.05)
            back = time.monotonic() - back
            time.sleep(1)
            c2 = counts()
            d = {n: after[n] - before[n] for n in NAMES[1:6]}
            noticed += 1
            say(f'a row lost, {noticed}, {place}', d['differ'] >= 1 and d['doubted'] >= 1 and d['whole_again'] == d['doubted'] and c1['stale'] > c0['stale'] and c2['stale'] == c1['stale'] and c2['commands'] > c1['commands'],
                **d, stale=c1['stale'] - c0['stale'], stale_later=c2['stale'] - c1['stale'], commands_later=c2['commands'] - c1['commands'], seconds_until_drawn=round(back, 1))
        if noticed < a.faults:
            say('rows lost that were drawn', False, wanted=a.faults, noticed=noticed, tries=tries)
    finally:
        over.set()
        g.set32(AUDIT, 0)
        g.set32(session.full('VirtualGeometryGroupFault'), 0)
        for n, v in was.items():
            g.set32(session.full('VirtualGeometry' + n), v)
    sys.exit(0 if ok else 1)


if __name__ == '__main__':
    main()
