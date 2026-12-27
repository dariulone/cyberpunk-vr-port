"""prove_groups.py -- mode 7 against the engine, bit for bit, in the running game (session.py launch first).

    py -3.13 -B tools/virtual_geometry/prove_groups.py [--frames 150] [--stages 3,6] [--out FILE]

Every frame a span's groups are drawn twice more into targets of the port's own: by the engine, one by one, and as
groups; the GPU compares depth, stencil and every colour target word by word (groups/proof.rs). For every stage: the frames
as they are, which have to be the same and to have drawn something in both eyes, and the control, in which the last draw of
every group is left out, which has to be found. Exit code 1: one of them did not hold.

--twice: the engine's own draws into both sets, no group at all: words that differ there are the GPU's own mistakes, and
their rate is what the first run's has to be held against. (Every pair of targets is compared twice, too: what differs
one time only was not in the targets.)

--trees N: with CyberpunkVR_VirtualGeometryGroupTrees at N (1 trees, 2 what is out of view left out, 4 what is turned
away left out); its control leaves out the side that is seen: some frames have to show
it (most clusters look both ways and are never left out; a span may have no other).

--one: a control more: every group has room for one command only.

--overflow: the walks have room for 8 nodes and draw the chunk whole when that is not enough: the same picture, and
`no_room` above 0.

--backup: every command is made by the processor (the way out when the GPU's list cannot be made): the same picture.

--alternate N: instead of all that N rounds of --frames as the engine twice and as groups, one after the other in one
launch: the same targets in the same memory. This card's own mistakes sit in places of that memory and come and go with the
launch; only so can their rate be held against that of the groups.

--controls: instead, what the comparison itself has to find: one triangle of one draw left out; one bit changed in the
second set's copy of each target in turn; the right eye's half of the colours moved by 1 and by 2 pixels; and with the last
group's draws the engine's own, right behind the groups' commands: the same as it is, and not when its index buffer is not
bound again. The world is held still for it, and the triangle's draw is named by its chunk and place, not by its number:
the engine gives its draws in another order every frame. Of a stage's several spans the largest is looked at, every frame.

--turn: the head turns all the time, 60 degrees to either side at 90 degrees a second, and nods.

--jump: the player is put from one place to another 380 m away and back, every 4 seconds: the first frame there included,
whatever is streamed in behind it."""
import argparse
import json
import math
import sys
import threading
import time

import session

MODE, PROOF, STAGE, FAULT, TREES = (session.full('VirtualGeometry' + n) for n in ('Mode', 'GroupProof', 'GroupProofStage', 'GroupFault', 'GroupTrees'))


def of_one_row(g, frames):
    """Every so many frames (900) the port records all stages twice, to compare the eyes: that frame is the engine's alone, no
    group is in it and there is nothing to compare. A row of frames that fits between two of them begins behind one."""
    every, end = g.u32('CyberpunkVR_EngineSinglePassRevalidate'), time.monotonic() + 90
    while every and frames + 40 < every and time.monotonic() < end and not 1 < g.u64('CyberpunkVR_PresentTiming', 0) % every < every - frames - 30:
        time.sleep(.02)


def take(g, stage, frames, fault):
    path = session.vr_bench.PLUGIN_LOG / 'vg_proof.jsonl'
    of_one_row(g, frames)
    path.unlink(missing_ok=True)
    g.set32(FAULT, fault)
    g.set32(STAGE, stage)
    g.set32(PROOF, frames)
    end = time.monotonic() + 20 + frames / 8
    rows = []
    while len(rows) < frames and time.monotonic() < end:
        time.sleep(.5)
        rows = [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []
    g.set32(PROOF, 0)
    g.set32(FAULT, 0)
    time.sleep(.5)
    return rows


def seen(*a):
    rows = take(*a)
    return bool(rows) and all(r['different'] for r in rows)


def controls(g, a):
    at, proof_fault = session.full('VirtualGeometryGroupFaultAt'), session.full('VirtualGeometryGroupProofFault')
    least = session.full('VirtualGeometryGroupProofLeast')
    ok = True

    def say(stage, name, rows, good, more=''):
        nonlocal ok
        good = bool(rows) and good
        ok &= good
        if a.out:
            with open(a.out, 'a', encoding='utf-8') as f:
                f.writelines(json.dumps(dict(control=name != 'the engine last', name=name, trees=a.trees, turn=a.turn, **r)) + '\n' for r in rows)
        print(f"stage {stage} {name}: {len(rows)} frames of spans of {min((r['draws'] for r in rows), default=0)} to {max((r['draws'] for r in rows), default=0)} draws, {sum(r['different'] > 0 for r in rows)} differ, words {sorted({r['different'] for r in rows})[:4]}{more}: {'ok' if good else 'FAILED'}", flush=True)
    sys.path[:0] = [str(session.ROOT / 'tools/sim_harness')]
    import devgame
    devgame.cmd('freeze 1', wait='the world stands')
    time.sleep(2)
    try:
        for stage in map(int, a.stages.split(',')):
            g.set32(least, 0)
            g.set32(least, max((r['draws'] for r in take(g, stage, 60, 0)), default=0) * 9 // 10)
            rows = take(g, stage, 10, 0)
            formats = rows[0]['formats'] if rows else []
            targets = sum(t[1] + t[2] > 0 or i == 0 for i, t in enumerate(rows[0]['targets_different_left_right'])) if rows else 0
            say(stage, 'as it is', rows, all(r['different'] == 0 for r in rows), f'; formats (DXGI, depth first) {formats}')
            # a triangle: that of the first draw whose last one is seen in 8 frames out of 8 (a small one falls between the
            # pixels in some of the jitter's places)
            for n in range(200):
                g.set32(at, n)
                if seen(g, stage, 2, 1024) and seen(g, stage, 8, 1024):
                    break
            else:
                n = None
            rows = take(g, stage, a.frames // 5, 1024)
            say(stage, 'one triangle lost', rows, n is not None and sum(r['different'] > 0 for r in rows) > len(rows) / 2, f'; of draw {n}' if n is not None else '; none of 200 draws lost one that is seen')
            for t in range(targets):
                g.set32(proof_fault, t + 1)
                rows = take(g, stage, 10, 0)
                say(stage, f'one bit of target {t}', rows, all(r['different'] == 1 and r['again'] == 1 and r['first']['target'] == t and (int(r['first']['engine'], 16) ^ int(r['first']['groups'], 16)) == 1 for r in rows))
            for px in (1, 2) if stage != 3 else ():
                g.set32(proof_fault, px << 8)
                rows = take(g, stage, 10, 0)
                say(stage, f'the right eye moved by {px}', rows, all(r['different'] > 100 for r in rows))
            g.set32(proof_fault, 0)
            # as many of the last groups go back to the engine as it takes for the first of them to be in the picture
            for n in range(40):
                g.set32(at, n)
                if seen(g, stage | 1 << 28, 8, 2048):
                    break
            rows = take(g, stage | 1 << 28, a.frames, 0)
            say(stage, 'the engine last', rows, all(r['different'] == 0 for r in rows), f'; the last {n + 1} groups')
            rows = take(g, stage | 1 << 28, a.frames // 3, 2048)
            g.set32(at, 0)
            say(stage, 'the engine last, its index buffer not bound', rows, sum(r['different'] > 0 for r in rows) > len(rows) / 2)
    finally:
        g.set32(proof_fault, 0)
        g.set32(at, 0)
        g.set32(least, 0)
        devgame.cmd('freeze 0', wait='it goes on')
    return ok


def turn(over):
    s, t0 = session.sim(), time.monotonic()
    while not over.wait(.01):
        t = time.monotonic() - t0
        s.head(yaw=60 - abs(t * 90 % 240 - 120), pitch=12 * math.sin(t), roll=0., pos=(0., 1.7, 0.))
    s.head(yaw=0., pitch=0., roll=0., pos=(0., 1.7, 0.))


def jump(over):
    sys.path[:0] = [str(session.ROOT / 'tools/sim_harness')]
    import devgame
    devgame.cmd('god')
    places, n = ((-1432.0, 1266.0, 23.3, 0), (-1209.6, 1570.4, 23.2, 180)), 0
    while not over.wait(4):
        n += 1
        devgame.cmd('teleport {} {} {} {}'.format(*places[n % 2]), wait='teleport')
    devgame.cmd('teleport {} {} {} {}'.format(*places[0]), wait='teleport')
    print(f'put from place to place {n} times')


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--frames', type=int, default=150)
    p.add_argument('--stages', default='3,6')
    p.add_argument('--least', type=int, default=120, help='consecutive frames there have to be, but in a control')
    p.add_argument('--out')
    p.add_argument('--twice', action='store_true')
    p.add_argument('--trees', type=int, default=0)
    p.add_argument('--turn', action='store_true')
    p.add_argument('--jump', action='store_true')
    p.add_argument('--backup', action='store_true')
    p.add_argument('--one', action='store_true')
    p.add_argument('--overflow', action='store_true')
    p.add_argument('--alternate', type=int, default=0)
    p.add_argument('--controls', action='store_true')
    a = p.parse_args()
    g = session.game()
    was = g.u32(MODE)
    trees = g.u32(TREES)
    g.set32(TREES, a.trees)
    g.set32(MODE, 7)
    time.sleep(20 if a.trees else 4)
    ok = True
    over = threading.Event()
    turning = threading.Thread(target=turn, args=(over,))
    jumping = threading.Thread(target=jump, args=(over,))
    if a.turn:
        turning.start()
    if a.jump:
        jumping.start()
    try:
        if a.controls:
            ok = controls(g, a)
        for n in range(a.alternate):
            for stage in map(int, a.stages.split(',')):
                for twice in ((True, False) if n % 2 == 0 else (False, True)):
                    rows = take(g, stage | (1 << 29 if twice else 0), a.frames, 0)
                    if a.out:
                        with open(a.out, 'a', encoding='utf-8') as f:
                            f.writelines(json.dumps(dict(control=False, round=n, twice=twice, trees=a.trees, turn=a.turn, **r)) + '\n' for r in rows)
                    differ = [r for r in rows if r['different']]
                    print(f"round {n} stage {stage} {'the engine twice' if twice else 'groups'}: {len(rows)} frames, {len(differ)} differ:",
                          *[f"{r['first']['row']}/{r['first']['word']} {int(r['first']['engine'], 16) >> 10 & 1}{int(r['first']['groups'], 16) >> 10 & 1}" if r['different'] == 1 else r['different'] for r in differ], flush=True)
        for stage in map(int, a.stages.split(',')) if not a.alternate and not a.controls else ():
            faults = ((0, 'the engine twice'),) if a.twice else ((0, 'as it is'), (2, 'one draw of every group lost'))
            if a.one:
                faults += ((128, 'one command of every group'),)
            if a.trees & 4 and not a.backup and not a.overflow:  # (the backup draws the chunks whole)
                faults += ((32, 'the seen side left out'),)
            for fault, name in faults:
                fault |= 64 * a.backup | 256 * a.overflow
                g.set32(FAULT, fault & ~2)
                time.sleep(.5)
                before = {k: round(v, 1) for k, v in session.cuts(g, 1.0).items()} if a.trees else None
                if before:
                    print('  a frame:', json.dumps(before))
                    if a.out:
                        with open(a.out, 'a', encoding='utf-8') as f:
                            f.write(json.dumps(dict(cuts=before, fault=fault, trees=a.trees, turn=a.turn)) + '\n')
                    if a.overflow and not before['no_room'] > 0:
                        print('no walk was short of room: FAILED')
                        ok = False
                rows = take(g, stage | (1 << 29 if a.twice else 0), a.frames, fault)
                if a.out:
                    with open(a.out, 'a', encoding='utf-8') as f:
                        f.writelines(json.dumps(dict(control=bool(fault & 191), backup=a.backup, twice=a.twice, trees=a.trees, turn=a.turn, **r)) + '\n' for r in rows)
                run = best = 0
                for x, y in zip([None] + rows, rows):
                    run = run + 1 if x and y['frame'] == x['frame'] + 1 else 1
                    best = max(best, run)
                differ = sum(r['different'] != 0 for r in rows)
                # the colours alone, but in the depth pass: the others' depth is the frame's own
                own = slice(0, 1) if stage == 3 else slice(2, None)
                seen = [min((sum(t[e] for t in r['targets_different_left_right'][own]) for r in rows), default=0) for e in (1, 2)]
                draws = [f(r['draws'] for r in rows) for f in (min, max)] if rows else []
                good = len(rows) == a.frames and (best >= a.least or fault & 191) and min(seen) > 0 and (differ > 0 if fault & 32 else differ == len(rows) if fault & 191 else differ == 0)
                ok &= good
                print(f"stage {stage} {name}: {len(rows)} frames, {best} in a row, {draws} draws in {[f(r['groups'] for r in rows) for f in (min, max)] if rows else []} groups, "
                      f"words drawn at least left {seen[0]} right {seen[1]}, frames with a difference {differ}, with words {sum(r['different'] for r in rows)} and the second time {sum(r['again'] for r in rows)}: {'ok' if good else 'FAILED'}", flush=True)
    finally:
        over.set()
        g.set32(MODE, was)
        g.set32(TREES, trees)
    sys.exit(0 if ok else 1)


if __name__ == '__main__':
    main()
