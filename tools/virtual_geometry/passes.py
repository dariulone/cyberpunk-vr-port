"""passes.py -- mode 7 with errors allowed: a chunk is of one detail in every pass of a frame: passes.py --out FILE.

session.py launch first. The depth pass and the passes that shade behind it have to draw one surface: where one of them
simplifies a chunk and another draws it as it is (or the engine does), pixels fall behind the depth that is there already,
and stay empty for that frame. The port counts it (groups/scene.rs CyberpunkVR_VirtualGeometryGroupDetails): chunks of a
frame that one pass drew as they are and another was let draw with errors.

The count goes on while the head rests and turns, while the player is taken from district to district (new things, trees that
have just been made, groups that go back to the engine), and while a stage is taken from the port: one pair of its records is
said to differ (CyberpunkVR_EngineSinglePassFault), so the engine draws that stage alone, eye after eye, for --ban frames and
the 60 behind them. Everything has to be counted without one chunk of two details, and with chunks that were let have errors.
`-as-before`, the control: errors stay allowed while the stage is the engine's (CyberpunkVR_VirtualGeometryGroupFault at
8192); there the count has to find some. Exit code 1: any of it did not hold."""
import argparse
import json
import sys
import time

import prove_groups
import session

sys.path[:0] = [str(session.ROOT / 'tools/sim_harness')]
import devgame  # noqa: E402

DISTRICTS = 'kabuki', 'downtown', 'pacifica', 'arroyo', 'northside', 'glen', 'badlands', 'japantown', 'rancho'
SINGLE = 'CyberpunkVR_EngineSinglePass'


def holds(r):
    """One event: chunks were let have errors, and none was of two details; with the port's old behaviour some were."""
    good = r['with_errors'] > 0 and r['frame'] > 200 and (r['two_details'] > 0 if r['control'] else r['two_details'] == 0)
    if 'stage' not in r:
        return good and r['bans'] == 0
    # (its own ban and no other; nothing was simplified for as long as it lasted, but with the old behaviour; and then again)
    return good and r['bans'] == 1 and r['recorded_twice'] > 0 and r['afterwards'] > 0 and (r['frames_without_errors'] == 0 if r['control'] else r['frames_without_errors'] >= r['ban'])


def verdict(rows):
    said = [f"{r['event']}{' ' + str(r['stage']) if 'stage' in r else ''}: {r['frame']} frames, {r['with_errors']} chunks let have errors, {r['two_details']} of two details in one frame, "
            f"{r['frames_without_errors']} frames that allowed none: {'as it has to be' if holds(r) else 'NO'}" for r in rows]
    taken = {(r['stage'], r['control']) for r in rows if 'stage' in r}
    there = {'at rest', 'turning', 'districts'} <= {r['event'] for r in rows} and {(3, False), (3, True), (6, False), (6, True)} <= taken
    return there and all(map(holds, rows)), said


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--out')
    p.add_argument('--stages', default='3,6', help='the stages taken from the port, one after the other')
    p.add_argument('--trees', type=int, default=31)
    p.add_argument('--error', type=int, default=50, help='hundredths of a pixel')
    p.add_argument('--ban', type=int, default=600)
    a = p.parse_args()
    g, s = session.game(), session.sim()
    was = {n: g.u32(session.full('VirtualGeometry' + n)) for n in ('Mode', 'GroupTrees', 'GroupTreeLeast', 'ErrorPx')}
    ban_was = g.u32(SINGLE + 'BanFrames')
    said = []

    def read():
        d = [g.u64('CyberpunkVR_VirtualGeometryGroupDetails', i) for i in range(4)]
        c = [g.u64(SINGLE + 'Counts', i) for i in (9, 14, 1)]
        return dict(frame=g.u64('CyberpunkVR_PresentTiming', 0), two_details=d[0], last=d[1], with_errors=d[2], frames_without_errors=d[3], bans=c[0], compared_frames=c[1], recorded_twice=c[2])

    def event(name, do, control=False):
        """What was counted while `do` ran."""
        x = read()
        more = do() or {}
        y = read()
        r = {k: y[k] - x[k] for k in x if k != 'last'}
        r.update(event=name, first_frame=x['frame'], last_of_two=y['last'] if r['two_details'] else None, coarser=session.cuts(g, 1.0)['clusters_coarser'], trees=a.trees, error=a.error, ban=a.ban, control=control, **more)
        r.update(ok=holds(r))
        said.append(r)
        print(json.dumps(r), flush=True)
        if a.out:
            with open(a.out, 'a', encoding='utf-8') as f:
                f.write(json.dumps(r) + '\n')

    def turn(seconds):
        end = time.monotonic() + seconds
        n = 0
        while time.monotonic() < end:
            yaw = (n * 7) % 360
            s.head(yaw=float(yaw - 360 if yaw > 180 else yaw), pitch=0., roll=0., pos=(0., 1.7, 0.))
            time.sleep(.1)
            n += 1

    def districts():
        import tour
        for place in DISTRICTS:
            tour.land(tour.PLACES[place], 3)
            turn(6)
        devgame.cmd('teleport -1432 1266 23.3 0', wait='teleport')
        time.sleep(8)

    def taken(stage):
        """The stage is said to differ in the next frame that records all of them twice; until the port has it again."""
        n, bans = g.u64('CyberpunkVR_PresentTiming', 0), g.u64(SINGLE + 'Counts', 9)
        g.set32(SINGLE + 'Fault', stage + 1)
        end = time.monotonic() + 90
        while g.u64(SINGLE + 'Counts', 9) == bans and time.monotonic() < end:
            turn(.3)
        at = g.u64('CyberpunkVR_PresentTiming', 0)
        while g.u64('CyberpunkVR_PresentTiming', 0) < at + a.ban + 200 and time.monotonic() < end + 90:
            turn(.5)
        x = read()
        turn(4)
        return dict(stage=stage, waited=at - n, state=g.u32(SINGLE + 'Stages', 4 * stage), afterwards=read()['with_errors'] - x['with_errors'])
    try:
        devgame.cmd('god')
        for n, v in (('GroupTreeLeast', 100), ('ErrorPx', a.error), ('GroupTrees', a.trees), ('Mode', 7)):
            g.set32(session.full('VirtualGeometry' + n), v)
        g.set32(SINGLE + 'BanFrames', a.ban)
        time.sleep(15)
        print('the stages the port records once:', [i for i in range(64) if g.u32(SINGLE + 'Stages', 4 * i) == 2], flush=True)
        event('at rest', lambda: time.sleep(20))
        event('turning', lambda: turn(30))
        for stage in map(int, a.stages.split(',')):
            event('a stage taken', lambda: taken(stage))
            g.set32(prove_groups.FAULT, 8192)
            event('a stage taken-as-before', lambda: taken(stage), True)
            g.set32(prove_groups.FAULT, 0)
        event('districts', districts)
    finally:
        g.set32(prove_groups.FAULT, 0)
        g.set32(SINGLE + 'Fault', 0)
        g.set32(SINGLE + 'BanFrames', ban_was)
        for n, v in was.items():
            g.set32(session.full('VirtualGeometry' + n), v)
        s.head(yaw=0., pitch=0., roll=0., pos=(0., 1.7, 0.))
    ok = verdict(said)[0]
    print('IT HOLDS' if ok else 'IT DOES NOT HOLD')
    sys.exit(0 if ok else 1)


if __name__ == '__main__':
    main()
