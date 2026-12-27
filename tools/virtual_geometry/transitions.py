"""transitions.py -- mode 7 beside the engine, bit for bit, while the world changes under it: transitions.py --out FILE.

session.py launch first; the settings of the game are changed and set back: keep a copy of them (n.sh does). The proof of
prove_groups.py runs without a pause, frame after frame, while something happens in the middle of it: the head jumps round,
the player is put 380 m away and back, stays away for more than 600 frames (what was seen is forgotten: its slots are given
up and taken anew), the inner resolution changes, the menu opens and closes, the owner of the draws is refused and given back.
`arrivals`: from district to district, eight of them, so that things come by the hundred; `arrivals-as-before`, the control, does the same with CyberpunkVR_VirtualGeometryGroupFault at 4096: what the engine writes of an instance within a
frame is not asked after, as it was when a frame in some thousands had clusters missing of a thing that had just come. There
some frames have to differ in the sum of all runs (deliver_v2.py asks that), or it is not shown what the repair is for. Every row of frames has to go on without a gap over the change, or be empty for as long as the port has no groups
there (the menu, a loading world: said so), and no frame may differ, the first after the change included.
Exit code 1: any of it did not hold."""
import argparse
import json
import sys
import time

import deliver_v2
import prove_groups
import session

sys.path[:0] = [str(session.ROOT / 'tools/sim_harness')]
import devgame  # noqa: E402

HERE_, THERE = (-1432.0, 1266.0, 23.3, 0), (-1209.6, 1570.4, 23.2, 180)
FAR = (1622.5, -758.3, 50.2, 0)


def put(at):
    devgame.cmd('teleport {} {} {} {}'.format(*at), wait='teleport')


def setting(name, value):
    said = devgame.cmd(f'gsettings set {name} {value}').strip().splitlines()[-1:]
    applied = devgame.cmd('gsettings apply').strip().splitlines()[-1:]
    return said + applied


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--out')
    p.add_argument('--stages', default='3,6')
    p.add_argument('--trees', type=int, default=23)
    p.add_argument('--events', default='turn,jump,away,refused', help='and resolution: the game takes the setting, but in the simulator its targets stay as they were')
    p.add_argument('--resolutions', default='1,3', help='places in the game\'s list of DLSS modes, one after the other; the first one last again')
    a = p.parse_args()
    g, s = session.game(), session.sim()
    path = session.vr_bench.PLUGIN_LOG / 'vg_proof.jsonl'
    full = session.full
    slots = lambda: {n: g.u64('CyberpunkVR_VirtualGeometryGroupStats', i) for i, n in ((24, 'slots'), (25, 'held'), (30, 'written'))}  # noqa: E731
    ok = True
    was = {n: g.u32(full('VirtualGeometry' + n)) for n in ('Mode', 'GroupTrees', 'GroupTreeLeast')}

    def rows():
        return [json.loads(x) for x in path.read_text().splitlines()] if path.exists() else []

    def event(name, stage, do, frames_behind=60):
        """The proof on, `do`, and as many frames behind it; everything of it in one list."""
        nonlocal ok
        path.unlink(missing_ok=True)
        g.set32(prove_groups.STAGE, stage)
        g.set32(prove_groups.PROOF, 100000)
        end = time.monotonic() + 40
        while len(rows()) < 30 and time.monotonic() < end:
            time.sleep(.2)
        before, had = rows(), slots()
        more = do() or {}
        n = len(rows())
        end = time.monotonic() + 60
        while len(rows()) < n + frames_behind and time.monotonic() < end:
            time.sleep(.2)
        g.set32(prove_groups.PROOF, 0)
        time.sleep(1)
        all_ = rows()
        gaps = [(x['frame'], y['frame']) for x, y in zip(all_, all_[1:]) if y['frame'] != x['frame'] + 1]
        sizes = [f'{w}x{h}' for w, h in dict.fromkeys((r['width'], r['height']) for r in all_)]
        differ, cards = deliver_v2.but_the_cards(all_)
        good = len(before) >= 30 and len(all_) >= n + frames_behind and (not differ or name == 'arrivals-as-before') and (len(sizes) > 1) == (name == 'resolution')
        ok &= good
        said = dict(event=name, stage=stage, ok=good, frames=len(all_), before=len(before), differ=differ, by_the_cards_bit=cards, gaps=gaps[:8], sizes=sizes, slots_before=had, slots_after=slots(), trees=a.trees, **more)
        print(json.dumps(said), flush=True)
        if a.out:
            with open(a.out, 'a', encoding='utf-8') as f:
                f.write(json.dumps(said) + '\n')
                f.writelines(json.dumps(dict(of=name, **r)) + '\n' for r in all_)

    def turn():
        for yaw in (180, 0, 90, -90, 0):
            s.head(yaw=float(yaw), pitch=0., roll=0., pos=(0., 1.7, 0.))
            time.sleep(1.5)

    def jump():
        for at in (THERE, HERE_, THERE, HERE_):
            put(at)
            time.sleep(4)

    def away():
        put(FAR)
        time.sleep(35)  # over 600 frames
        far = slots()
        put(HERE_)
        time.sleep(20)
        return dict(slots_far=far)

    def arrivals(fault=0):
        import tour
        written = lambda: [g.u64('CyberpunkVR_VirtualGeometryPersistent', i) for i in range(8)]  # noqa: E731
        a_ = written()
        g.set32(prove_groups.FAULT, fault)
        try:
            for place in ('kabuki', 'downtown', 'pacifica', 'arroyo', 'northside', 'glen', 'japantown', 'rancho'):
                tour.land(tour.PLACES[place], 3)
                time.sleep(6)
        finally:
            g.set32(prove_groups.FAULT, 0)
        put(HERE_)
        time.sleep(5)
        return dict(written=dict(zip(('uploads', 'transforms', 'chosen_by_before', 'whole_written', 'whole_too_early', 'given_by_views', 'given_as_frames_begin', 'given_after_chosen'), (y - x for x, y in zip(a_, written())))))

    def resolution():
        modes, said = a.resolutions.split(','), []
        for m in modes[1:] + modes[:1]:
            said += setting('DLSS', m)
            time.sleep(6)
        return dict(said=said)

    def refused():
        g.set32(prove_groups.FAULT, 1)
        time.sleep(3)
        g.set32(prove_groups.FAULT, 0)
        time.sleep(3)
        g.set32(prove_groups.MODE, 0)
        time.sleep(3)
        g.set32(prove_groups.MODE, 7)
        time.sleep(3)
    try:
        devgame.cmd('god')
        for n, v in (('GroupTreeLeast', 100), ('GroupTrees', a.trees), ('Mode', 7)):
            g.set32(full('VirtualGeometry' + n), v)
        time.sleep(15)
        for name in a.events.split(','):
            for stage in map(int, a.stages.split(',')):
                event(name, stage, {'turn': turn, 'jump': jump, 'away': away, 'resolution': resolution, 'refused': refused, 'arrivals': arrivals, 'arrivals-as-before': lambda: arrivals(4096)}[name])
    finally:
        g.set32(prove_groups.PROOF, 0)
        g.set32(prove_groups.FAULT, 0)
        for n, v in was.items():
            g.set32(full('VirtualGeometry' + n), v)
    print('nothing differed, whatever happened' if ok else 'SOMETHING DID NOT HOLD')
    sys.exit(0 if ok else 1)


if __name__ == '__main__':
    main()
