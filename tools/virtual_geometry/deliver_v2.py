"""deliver_v2.py -- the delivery of docs/virtual-geometry-v2 (VG-251-v2) out of what was measured.

    py -3.13 -B tools/virtual_geometry/deliver_v2.py [--out build/vg-delivery/candidate] [--evidence build/vg-delivery]

Every one of the 72 checks is OPEN until status_v2.json says otherwise, and PASS only when its `rules` below, which read
the raw files again, hold: a PASS in the table without a rule, with a rule that does not hold, or without three different files
of evidence stops the program. FAIL and BLOCKED need their reason. The evidence is copied, never changed; attempts.jsonl is
copied whole. At the end the task's own verify.py is asked, and what it says is printed and kept: it accepts nothing with a
check that is not PASS."""
import argparse
import csv
import hashlib
import json
import shutil
import statistics
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
SPEC = ROOT / 'docs/virtual-geometry-v2/docs/virtual-geometry-v2'
LANE = (2, 1, 0x400)  # x mod 8, y mod 8, the depth bit the bench's card errs in (faults/gpu-bit-errors.md)


def rows(path):
    return [json.loads(line) for line in path.read_text(encoding='utf-8').splitlines() if line.startswith('{')]


def the_cards(r):
    """A frame that differs in nothing but the card's own faulty bit."""
    f = r['first']
    return r['different'] == 1 and f['target'] == 0 and (f['word'] % 8, f['row'] % 8, int(f['engine'], 16) ^ int(f['groups'], 16)) == LANE


# ---- rules: (does it hold, what was found)

def same_picture(paths, least=120, frames=150):
    """prove_groups.py: whole runs of consecutive frames without a difference but the card's, every control found."""
    said, ok = [], True
    for p in paths:
        runs = {}
        for r in rows(p):
            if 'stage' in r:
                runs.setdefault((r['stage'], r['control']), []).append(r)
        ok &= any(not c for _, c in runs) and any(c for _, c in runs)
        # every stage has its own control, and something is drawn in both eyes in every frame (the depth pass: in its depth;
        # the others: in their colours)
        ok &= all((stage, True) in runs for stage, control in runs if not control)
        for (stage, control), rs in sorted(runs.items()):
            differ = [r for r in rs if r['different']]
            own = slice(0, 1) if stage == 3 else slice(2, None)
            seen = [min(sum(t[e] for t in r['targets_different_left_right'][own]) for r in rs) for e in (1, 2)]
            ok &= min(seen) > 0
            if control:
                found = len(differ) > 0
                said.append(f'{p.name}, stage {stage}, controls: {len(differ)} of {len(rs)} frames show the damage')
            else:
                run = best = 1
                for a, b in zip(rs, rs[1:]):
                    run = run + 1 if b['frame'] == a['frame'] + 1 else 1
                    best = max(best, run)
                others = [r for r in differ if not the_cards(r)]
                found = len(rs) >= frames and best >= least and not others
                said.append(f'{p.name}, stage {stage}: {len(rs)} frames, {best} in a row, {len(differ)} with the card\'s faulty bit, {len(others)} with any other difference; in {sum(r.get("back", 0) > 0 for r in rs)} of them groups had gone back to the engine; words drawn in a frame at least {seen[0]} left, {seen[1]} right')
            ok &= found
    return ok, said


def alternating(paths, frames=3000):
    """prove_groups.py --alternate: in every launch so many frames of the groups and of the engine drawn twice, in turn; the
    groups differ in no more frames than the engine does from itself, and in nothing but the card's faulty bit."""
    said, ok = [], True
    for p in paths:
        kinds = {True: [], False: []}
        for r in rows(p):
            kinds[r['twice']].append(r)
        bad = {k: sum(r['different'] > 0 for r in v) for k, v in kinds.items()}
        own = lambda r: slice(0, 1) if r['stage'] == 3 else slice(2, None)  # noqa: E731
        seen = min((sum(t[e] for t in r['targets_different_left_right'][own(r)]) for r in kinds[False] for e in (1, 2)), default=0)
        ok &= min(map(len, kinds.values())) >= frames and bad[False] <= bad[True] and seen > 0 and all(the_cards(r) for r in kinds[False] if r['different'])
        said.append(f'{p.name}: the groups differ in {bad[False]} of {len(kinds[False])} frames, the engine drawn twice in {bad[True]} of {len(kinds[True])}; words drawn in an eye at least {seen}')
    return ok, said


def less_work(paths, way='groups', base='stock', noise='stock2'):
    """cpu_work.py: the threads' time falls by more than twice the difference of stock with itself, interval below 0."""
    import statistics

    import cpu_work
    said, ok = [], True
    for p in paths:
        by = {}
        for r in rows(p):
            by.setdefault(r['way'], {}).setdefault(r['round'], sum(r['threads'].values()))
        d = [by[way][n] - by[base][n] for n in by[way] if n in by[base]]
        aa = statistics.median(abs(by[noise][n] - by[base][n]) for n in by[noise] if n in by[base])
        m, (low, high) = statistics.median(d), cpu_work.interval(d)
        ok &= m < -2 * aa and high < 0
        said.append(f'{p.name}: {way} {m:+.2f} ms of thread time a frame, 95 % {low:+.2f}..{high:+.2f}; |stock - stock| {aa:.2f}; {len(d)} rounds')
    return ok, said


def text_has(paths, needle):
    found = [needle in p.read_text(encoding='utf-8', errors='replace') for p in paths]
    return all(found), [f'{p.name}: "{needle}" {"there" if f else "NOT THERE"}' for p, f in zip(paths, found)]


def tests(paths, passed=(), failed=()):
    """Rust test logs: in the first file these tests pass and none fails; in the second every one of `failed` does."""
    import re
    said, ok = [], True
    for p, names, want in zip(paths, (passed, failed), ('ok', 'FAILED')):
        text = p.read_text(encoding='utf-8', errors='replace')
        for n in names:
            # (what a test prints may stand between its name and its result)
            m = re.search(rf'^test \S*{re.escape(n)} \.\.\. (.*?)(ok|FAILED)$', text, re.M | re.S)
            good = bool(m) and '\ntest ' not in m[1] and m[2] == want
            ok &= good
            said.append(f'{p.name}: {n}: {m[2] if m else "not there"}')
        if want == 'ok':
            whole = re.search(r'^test result: ok\. (\d+) passed; 0 failed', text, re.M)
            ok &= bool(whole)
            said.append(f'{p.name}: {whole[1] if whole else "NOT ALL"} passed, 0 failed')
    return ok, said


def soaks(paths, minutes=30, private_mb=400, card_mb=400):
    """soak.py: the whole time, no stop, no failure counted, no growth from the fifth minute on past the limits."""
    said, ok = [], True
    for p in paths:
        last = rows(p)[-1]
        grown = last['grown']
        good = last.get('summary') and not last['why'] and last['seconds'] >= minutes * 60 - 5 and not any(last['failures']) and grown['private_mb'] <= private_mb and grown['card_mb'] <= card_mb
        ok &= bool(good)
        said.append(f"{p.name}: {last['set'] or last['swing']}, {last['seconds']} s, {last['frames']} frames, stopped: {last['why']}, failures {last['failures']}, grown {grown} MB, longest still {last['longest_still_ms']} ms")
    return ok, said


def launches(paths, runs=10):
    """survive.py: as many launches in a row, none of which died."""
    said, ok = [], True
    for p in paths:
        r = rows(p)
        dead = [x for x in r if not x['alive']]
        ok &= len(r) >= runs and not dead
        said.append(f'{p.name}: {len(r)} launches, {len(dead)} died')
    return ok, said


def counted(paths, more_than_0=(), at_least=None, inside=None):
    """Lines of session.py's counters: these are above 0 (or what `at_least` says) in every one of them."""
    said, ok = [], True
    for p in paths:
        r = [x[inside] if inside else x for x in rows(p) if inside is None or inside in x]
        r = [x for x in r if any(k in x for k in more_than_0)]
        for k in more_than_0:
            low = min((x.get(k, 0) for x in r), default=0)
            ok &= low > (at_least or {}).get(k, 0)
            said.append(f'{p.name}: {k} at least {low} in {len(r)} lines')
    return ok, said


def fewer_cycles(paths, less='groups', base='stock', late='late', most=0.97):
    """record_cost.py: the processor's time to record the scene: the groups below `most` of the engine's own in the median
    round; the late replacement is not."""
    import statistics
    said, ok = [], True
    for p in paths:
        by = {}
        for r in rows(p):
            by.setdefault(r['way'], []).append((sum(s[0] for s in r['stages'].values()) + r['submit']) / (r['ghz'] * 1e6) / r['frames'])
        m = {k: statistics.median(v) for k, v in by.items()}
        ok &= m[less] < most * m[base] and (late not in m or m[late] >= most * m[base])
        said.append(f'{p.name}: ' + ', '.join(f'{k} {v:.2f} ms' for k, v in m.items()))
    return ok, said


def audited(paths, faults=5):
    """audit.py: the GPU's table was never other than its registry; every row lost on purpose was noticed, found, written
    again, and only then trusted."""
    said, ok = [], True
    for p in paths:
        r = rows(p)
        clean, lost = [x for x in r if 'slots' in x], [x for x in r if 'stale_later' in x]
        ok &= len(clean) == 1 and clean[0]['compared'] > 100_000 and clean[0]['differ'] == clean[0]['doubted'] == clean[0]['stale'] == 0 and clean[0]['written'] > 0
        ok &= len(lost) >= faults and all(x['differ'] >= 1 and x['stale'] >= 1 and x['whole_again'] == x['doubted'] >= 1 and x['stale_later'] == 0 and x['commands_later'] > 0 for x in lost)
        said += [f"{p.name}: {x['audits']} audits, {x['compared']} slots compared, {x['differ']} differ, {x['written']} written meanwhile" for x in clean]
        said += [f"{p.name}: {x['name']}: {x['stale']} draws noticed it, {x['differ']} rows found and written again, doubted {x['doubted']}, whole again {x['whole_again']}, stale draws after that {x['stale_later']}" for x in lost]
        said += [f"{p.name}: {x['name']}: {x.get('differ', 0)} rows found by the audits alone and written again" for x in r if 'lost' in x]
    return ok, said


def combinations(paths, times=(1, 2, 4)):
    """combos.py: for every multiplier the four combinations of chains and culling, each doing what it is asked and nothing
    else."""
    said, ok = [], True
    for p in paths:
        r = rows(p)
        for t in times:
            for chains in (1, 0):
                for cull in (1, 0):
                    x = [x for x in r if (x['times'], x['chains'], x['cull']) == (t, chains, cull)]
                    good = len(x) == 1 and (x[0]['reduced'] > 0) == bool(chains) and (x[0]['hidden'] > 0) == bool(cull)
                    ok &= good
                    said += [f"{p.name}: x{t}, chains {chains}, culling {cull}: {y['reduced']} instances a frame with fewer triangles, {y['hidden']} left out, {y['drawn_tris']} of {y['source_tris']} triangles" for y in x]
    return ok, said


def agreed(paths):
    """session.py lod with LodCheck=1: passes' choices were looked at, and none was another than the frame's first."""
    r = [(p.name, x) for p in paths for x in rows(p)]
    return bool(r) and all(x['checked'] > 0 and x['inconsistent'] == 0 for _, x in r), [f"{n}: {x['checked']} choices a frame looked at, {x['inconsistent']} other than the frame's first" for n, x in r]


def covered(paths, least=0.5):
    """groups.py: the groups' share of the cohort, in draws and in triangles, in every look at every stage. The shares are made
    again from the counts, over the whole cohort; and no more may be drawn than the census found to go into groups: an eye
    counted twice, or draws of the engine's among them, are more."""
    said, ok = [], True
    for p in paths:
        r = [x for x in rows(p) if x['over'] == 'every stage']
        # (what a census in mode 0 finds that could be in groups, and what the GPU counted in mode 7)
        done = [x for x in rows(p) if x['over'] == 'executed']
        ok &= len(r) >= 3 and len(done) >= 3 and all(x['stale'] == 0 for x in done)
        census = {x['name']: x['counts'] for x in r}
        for y in done:
            n = census[y['name']]
            # (everything is the engine's by nature or the cohort's)
            ok &= abs(n["the engine's"] + n['plain'] - n['draws']) <= 1
            for k, inside, made in (('plain', 'in groups', 'commands a frame'), ('plain triangles', 'triangles', 'triangles a frame')):
                could, share = n[inside] / n[k], y[made] / n[k]
                ok &= least <= share <= could * 1.02
                said.append(f"{p.name}: {k}: the GPU drew {share:.1%} of the cohort; {could:.1%} of it could be in groups")
        said.append(f"{p.name}: of everything drawn {min((x['draws of draws'] for x in r), default=0):.1%} of the draws, {min((x['triangles of all triangles'] for x in r), default=0):.1%} of the triangles could be in groups")
    return ok, said


def fewer_triangles(paths):
    """The counters of prove_groups.py: nothing coarser, and fewer triangles drawn than the source has, in every look."""
    said, ok = [], True
    for p in paths:
        r = [x['cuts'] for x in rows(p) if x.get('cuts', {}).get('triangles')]
        ok &= bool(r) and all(x['clusters_coarser'] == 0 and 0 < x['triangles_left'] < x['triangles'] for x in r)
        said += [f"{p.name}: {x['triangles_left']:.0f} of {x['triangles']:.0f} triangles a frame, {x['clusters_coarser']} coarser clusters" for x in r]
    return ok, said


def normals_and_motion(paths, views=8):
    """quality.py, of its rows the normals and the motion vectors alone: in every view every frame of mode 7 has the normals of
    the engine's frames within 5 degrees at p99, and the motion vectors are off by no more than the engine's; turned normals
    and spoilt vectors are refused. Its outlines are NOT asked here: they are held against frames of other moments, and the
    engine fails that itself (within_frame.py does it within one frame). How many frames failed there is said."""
    said, ok = [], True
    for p in paths:
        r = rows(p)
        seven = [x for x in r if 'eyes' in x and not x['fault'] and 7 in x['modes'] and not x['what'].startswith('errors')]
        eyes = [e for x in seven for e in x['eyes']]
        turned = [x for x in r if x.get('fault') == 'normal']
        near = lambda e: e['normals']['pixels'] > 100_000 and e['normals']['p99'] <= 5  # noqa: E731
        ok &= len({x['view'] for x in seven}) >= views and len(seven) >= 100 and all(map(near, eyes)) and all(x['cameras_apart'] == 0 for x in seven)
        ok &= len(turned) >= views and all(not all(map(near, x['eyes'])) for x in turned)
        zero = [x for x in r if x.get('modes') == [0, 0] and not x['fault'] and 'eyes' in x]
        said.append(f"{p.name}: normals: {len(seven)} frames of mode 7, p99 at the worst {max(e['normals']['p99'] for e in eyes)} degrees; turned by 7 degrees refused in {len(turned)} views. "
                    f"(Its outlines, not judged by this rule: {sum(not x['holds'] for x in seven)} of {len(seven)} frames of mode 7 and {sum(not x['holds'] for x in zero)} of {len(zero)} of mode 0 itself fail against frames of other moments)")
        turning = {m: [x['motion'] for x in r if x['what'] == f'motion, mode {m}'] for m in (0, 7)}
        spoilt = [x['motion'] for x in r if x['what'].startswith('control motion')]
        ok &= min(map(len, turning.values())) >= 4 and len(spoilt) == 3
        room = dict(off_p99=.1, off_beyond_half=.005, another_surface_before=.005)
        most = {n: max(x[n] for x in turning[0]) + w for n, w in room.items()}
        good = lambda x: x['pixels'] > 100_000 and x['camera_moved_px'] > 1 and all(x[n] <= most[n] for n in room)  # noqa: B023, E731
        ok &= all(map(good, turning[7])) and not any(map(good, spoilt))
        said.append(f"{p.name}: motion vectors against the cameras, p99: mode 0 up to {max(x['off_p99'] for x in turning[0])} px, mode 7 up to {max(x['off_p99'] for x in turning[7])} px, while the picture moves by {turning[7][0]['camera_moved_px']} px a frame; spoilt ones {', '.join(str(x['off_p99']) for x in spoilt)}")
    return ok, said


def faults_found(paths, frames=150):
    """prove_groups.py --controls: a triangle lost, one bit of every target, an eye moved by one pixel and by two, an index
    buffer not bound: each is found, and the engine drawing right behind the groups is not disturbed."""
    said, ok = [], True
    for p in paths:
        by = {}
        for x in rows(p):
            by.setdefault((x['stage'], x['name']), []).append(x)
        for stage in {s for s, _ in by}:
            targets = [n for s, n in by if s == stage and n.startswith('one bit of target')]
            ok &= len(targets) >= (2 if stage == 3 else 5) and all((stage, n) in by for n in ('as it is', 'one triangle lost', 'the engine last', 'the engine last, its index buffer not bound'))
            ok &= stage == 3 or all((stage, f'the right eye moved by {px}') in by for px in (1, 2))
        for (stage, name), r in sorted(by.items()):
            n = sum(x['different'] > 0 for x in r)
            if name in ('as it is', 'the engine last'):
                good = n == 0 and (name == 'as it is' or len(r) >= frames)
            elif name.startswith('one bit'):
                t = int(name.split()[-1])
                good = all(x['different'] == 1 and x['first']['target'] == t and (int(x['first']['engine'], 16) ^ int(x['first']['groups'], 16)) == 1 for x in r)
            elif name.startswith('the right eye'):
                good = all(x['different'] > 100 for x in r)
            else:
                good = n > len(r) / 2
            ok &= bool(r) and good
            said.append(f'{p.name}, stage {stage}, {name}: {n} of {len(r)} frames differ')
    return ok, said


def own_lists(folders, frames=120):
    """owned_modes.py: modes 2 to 5, a window of frames each that follow each other, as the port counted them. A mesh the
    game shows for the first time is the engine's until its list is built: one range in a thousand may be, each still has one
    owner, and what the port draws it draws whole."""
    said, ok = [], True
    for p in folders:
        w = {x['case']: x for x in rows(p)}
        quiet = lambda x: x['frames'] >= frames and x['last'] - x['first'] + 1 == x['frames'] and x['eligible'] > 0 and x['eligible'] == x['stock'] + x['executed'] + x['empty'] and not (x['wrongOwner'] or x['lostEvents'] or x['pending'] or x['stalls'])  # noqa: E731
        ok &= {'stock', 'replay', 'exact', 'force', 'restored', 'cull', 'lod'} <= set(w) and all(map(quiet, w.values()))
        x = w['exact']
        for y in (x, w['restored']):
            ok &= y['eligible'] == y['stock'] + y['executed'] + y['empty'] and y['executed'] >= .999 * y['eligible'] and y['sourceTris'] == y['issuedTris'] and .999 * y['eligibleTris'] <= y['issuedTris'] <= y['eligibleTris'] and (y['stock'] > 0 or y['issuedTris'] == y['eligibleTris'])
        ok &= w['stock']['executed'] == w['force']['executed'] == 0 and w['replay']['compared'] == w['replay']['matched'] >= frames
        ok &= w['cull']['executed'] > 0 and w['cull']['empty'] > 0 and w['lod']['executed'] > 0 and w['lod']['issuedTris'] < w['lod']['sourceTris']
        said.append(f"{p.parent.name}: mode 3: {x['frames']} frames, {x['executed']} of {x['eligible']} ranges by the port's own list, {x['stock']} the engine's for not being built yet, {x['issuedTris']} of {x['eligibleTris']} triangles; refused: {w['force']['executed']}; mode 2: {w['replay']['matched']} of {w['replay']['compared']} the same; "
                    f"mode 4: {w['cull']['executed']} drawn, {w['cull']['empty']} empty; mode 5: {w['lod']['issuedTris']} of {w['lod']['sourceTris']} triangles")
    return ok, said


def owner_changes(paths):
    """owned_modes.py --cycle: one row of frames without a gap: the engine, mode 3, refused, mode 3, the engine; every range has
    one owner in every frame, and no frame is divided between the two, but for a mesh that is new: one range in a thousand."""
    said, ok = [], True
    for p in paths:
        r, phases = rows(p), []
        for x in r:
            own = x['executed'] + x['empty']
            ok &= x['eligible'] == x['stock'] + own and not x['wrongOwner'] and not x['lostEvents']
            who = 'engine' if x['stock'] and not own else 'port' if x['stock'] <= .001 * x['eligible'] + .5 else 'both'
            if not phases or phases[-1][0] != who:
                phases.append([who, 0])
            phases[-1][1] += 1
        ok &= all(b['frame'] == a['frame'] + 1 for a, b in zip(r, r[1:])) and [w for w, _ in phases] == ['engine', 'port', 'engine', 'port', 'engine'] and min((n for _, n in phases), default=0) >= 10
        said.append(f"{p.parent.name}: {len(r)} frames in a row: " + ', '.join(f'{w} {n}' for w, n in phases))
    return ok, said


def one_owner(paths):
    """mapping.py: every draw's span, list, frame and eye again out of the rows, and the same rows spoilt."""
    import mapping
    said, ok = [], True
    for p in paths:
        r = mapping.read(p)
        wrong, made = mapping.owners(r)
        ok &= not wrong and made['both'] > 1000 and made['frames'] >= 3
        said.append(f"{p.name}: {made['rows']} draws of {made['frames']} frames, {made['spans']} spans, {made['lists']} lists; {len(wrong)} without one owner")
        for how in ('two tasks mixed', 'a list used anew under its old generation', 'a draw for both eyes and for one'):
            found = mapping.owners(mapping.spoil(r, how))[0]
            ok &= bool(found)
            said.append(f'{p.name}, {how}: {"refused: " + found[-1][:120] if found else "NOT SEEN"}')
    return ok, said


def but_the_cards(frames):
    """How many frames differ, and in how many of them in the card's faulty bit alone."""
    differ = [r for r in frames if r['different']]
    cards = sum(the_cards(r) for r in differ)
    return len(differ) - cards, cards


def over_changes(paths, events=('turn', 'jump', 'away', 'refused')):
    """transitions.py: the proof goes on over every change; its own rows are counted again. No frame may differ but by the
    card's faulty bit, and by that no more than one frame in a thousand of a file."""
    said, ok = [], True
    for p in paths:
        r = rows(p)
        heads, frames = [x for x in r if 'event' in x], [x for x in r if 'of' in x]
        ok &= {(x['event'], x['stage']) for x in heads} >= {(e, s) for e in events for s in (3, 6)}
        for x in heads:
            f = [y for y in frames if (y['of'], y['stage']) == (x['event'], x['stage'])]
            differ, cards = but_the_cards(f)
            ok &= len(f) == x['frames'] >= 90 and differ == 0 and all(sum(t[1] + t[2] for t in y['targets_different_left_right']) > 0 for y in f)
            if x['event'] == 'away':
                ok &= x['slots_far']['slots'] < x['slots_before']['slots'] and x['slots_after']['written'] > x['slots_far']['written']
            said.append(f"{p.name}: {x['event']}, stage {x['stage']}: {len(f)} frames, {differ} differ" + (f', {cards} by the card\'s faulty bit' if cards else '') + (f"; places in the table {x['slots_before']['slots']}, {x['slots_far']['slots']} far away, {x['slots_after']['slots']} back" if 'slots_far' in x else ''))
        ok &= but_the_cards(frames)[1] <= len(frames) / 1000
    return ok, said


def things_that_come(paths):
    """transitions.py --events arrivals,arrivals-as-before over all files: with the repair no frame differs, in either stage of
    any scene, though transforms were written within their frame, and none was given to the GPU by a view after it had been
    chosen by; without it some frame does. (Until ee0133d1 no transform was to be written after it had been asked for at all:
    123 were in one run without a frame that differed, and whether for that frame or for the next was not counted; it is
    since. The views' queues are counted from the first journey to the last, the frames from 30 before to 60 behind it; a
    first form of this rule compared the two as they are.)"""
    said, ok, before, runs = [], True, 0, 0
    for p in paths:
        r = rows(p)
        heads, frames = [x for x in r if 'event' in x], [x for x in r if 'of' in x]
        ok &= {(x['event'], x['stage']) for x in heads} >= {(e, s) for e in ('arrivals', 'arrivals-as-before') for s in (3, 6)}
        for x in heads:
            f = [y for y in frames if (y['of'], y['stage']) == (x['event'], x['stage'])]
            differ = [y for y in f if y['different'] and not the_cards(y)]  # (the card's bit is no sign of the old behaviour either)
            cards = but_the_cards(f)[1]
            ok &= len(f) == x['frames'] >= 300 and cards <= max(1, len(f) / 1000)
            if x['event'] == 'arrivals':
                runs += 1
                ok &= not differ and x['written']['whole_written'] > 0 and x['written']['given_by_views'] >= .99 * (x['frames'] - x['before'] - 60) and x['written']['given_after_chosen'] == 0
            else:
                before += len(differ)
            said.append(f"{p.name}: {x['event']}, stage {x['stage']}: {len(f)} frames, {len(differ)} differ{' by ' + str([y['different'] for y in differ][:6]) + ' words' if differ else ''}; within their frame {x['written']['transforms']} transforms were written, "
                        f"{x['written']['whole_written']} walks for one of them were left whole and {x['written']['whole_too_early']} asked before the view gave its queue; {x['written']['chosen_by_before']} came after they had been chosen by, {x['written']['given_after_chosen']} of them for the same frame")
    return ok and before > 0 and runs >= 4, said


def with_reasons(paths, must=('other_shader', 'other_node', 'tiny', 'instances', 'force_fallback')):
    """reasons.py: each reason was brought about and counted; what is forbidden drew nothing."""
    said, ok = [], True
    for p in paths:
        r = rows(p)
        have = {x['must_have'] for x in r if x['must_have'] and x['reasons'].get(x['must_have'], 0) > 0}
        ok &= set(must) <= have and all(x['ok'] for x in r)
        said += [f"{p.name}: {x['situation']}: {x['reasons']}, drawn by the port {x['executed']}" for x in r]
    return ok, said


def files_kept(paths, most_waiting=64):
    """cache_live.py: an empty folder, the same one again, and with every file spoilt."""
    said, ok = [], True
    for p in paths:
        by = {x['launch']: x for x in rows(p)}
        c, w, s = by['cold'], by['warm'], by['spoilt']
        for x in (c, w, s):
            v = x['window']
            ok &= v['frames'] >= 60 and v['executed'] > 0 and v['eligible'] > 0 and not (v['two_owners'] or v['wrongOwner'] or v['lostEvents'] or x['at_first']['two_owners']) and x['waiting_at_most'] <= most_waiting
        ok &= c['at_first']['stock'] > 0 and c['disk_hits'] == 0 and c['built'] > most_waiting and c['files'] > 0
        ok &= w['disk_hits'] > most_waiting and w['written_over'] == 0
        ok &= s['made_again'] == s['made_again_the_same'] > 0 and set(s['made_again_by_how']) == {'a bit', 'cut', 'version'} and min(s['made_again_by_how'].values()) > 0
        said.append(f"{p.name}: an empty folder: {c['built']} built, {c['disk_hits']} read, at most {c['waiting_at_most']} waiting, {c['at_first']['stock']} ranges the engine's in the first frames; again: {w['disk_hits']} read, {w['built']} built, {w['written_over']} files written over; "
                    f"all {s['spoilt']} files spoilt: {s['made_again']} made again, {s['made_again_the_same']} of them byte for byte ({s['made_again_by_how']}); two owners in no frame")
    return ok, said


def taxed(paths, launches=4, windows=3):
    """tax.py: no bound of the task's own: that both builds were measured in turn, as often, and what came out."""
    said, ok = [], True
    for p in paths:
        r = rows(p)
        by = {b: [x for x in r if x['build'] == b] for b in ('old', 'new')}
        ok &= all(len(v) == launches * windows and len({x['launch'] for x in v}) == launches and len({x['dllSha256'] for x in v}) == 1 for v in by.values()) and by['old'][0]['dllSha256'] != by['new'][0]['dllSha256']
        for k in ('critical', 'work', 'gpu', 'interval'):
            each = [statistics.median(x[k] for x in by['new'] if x['launch'] == n) - statistics.median(x[k] for x in by['old'] if x['launch'] == n) for n in range(launches)]
            said.append(f"{p.name}: {k}: before any of it {statistics.median(x[k] for x in by['old']):.2f}, now in mode 0 {statistics.median(x[k] for x in by['new']):.2f}; by pair of launches {', '.join(f'{d:+.2f}' for d in each)}")
    return ok, said


def by_its_tool(paths, tool):
    """What gaze.py, finer.py, within_frame.py and passes.py ask of their own rows, asked again of the file."""
    import importlib
    said, ok = [], True
    for p in paths:
        good, words = importlib.import_module(tool).verdict(rows(p))
        ok &= good
        said += [f'{p.name}: {w}' for w in words]
    return ok, said


def alike(paths, most=0.01, views=6, differ=False):
    """compare_views.py: the share of either eye's picture that differs in every round; `differ`: it has to, in every view."""
    said, ok = [], True
    for p in paths:
        r = rows(p)
        v = [x['over12'] for x in r]
        ok &= len(r) >= views and (min(v) > 1 if differ else max(v) <= most)
        said.append(f'{p.name}: {len(r)} views, {min(v):.4f} to {max(v):.4f} % of the picture differs')
    return ok, said


def frozen(paths, least=0.5, frames=450, blocks=12):
    """final_series.py: the plan is the one that was frozen, its three profiles are the files it names, and the windows, the
    intervals and the summary come out of the frames again: four pairs, two series, twelve blocks in three starts, every window
    steady and whole, more than half of the cohort in every window of mode 7."""
    import csv as csv_

    import final_series
    said, ok = [], True
    for p in paths:
        folder = p.parent
        doc = json.loads(p.read_text(encoding='utf-8'))
        ok &= sha(p) == (folder / 'plan.sha256').read_text().strip() and all(sha(folder / f'profiles/mode{n}.json') == h for n, h in doc['profiles'].items()) and len(set(doc['profiles'].values())) == 3
        windows, ci, summary = final_series.compute(folder)
        with (folder / 'windows.csv').open(encoding='utf-8', newline='') as f:
            ok &= list(csv_.DictReader(f)) == [{k: str(v) for k, v in w.items()} for w in windows]
        ok &= ci == json.loads((folder / 'ci.json').read_text(encoding='utf-8')) and summary == json.loads((folder / 'summary.json').read_text(encoding='utf-8'))
        made = {}
        for w in windows:
            made.setdefault((w['scene'], w['baseline'], w['series']), []).append(w)
            ok &= w['steady'] == 1 and not any(w[k] for k in ('stalls', 'lost', 'pending', 'wrongOwner', 'errors')) and w['dllSha256'] == doc['dllSha256']
        ok &= len(made) == 8 and all(len(v) == 4 * blocks and len({w['run'] for w in v}) >= 3 for v in made.values()) and doc['frames'] == frames
        cover = [x for x in summary if x['metric'] == 'coverage']
        ok &= len(cover) == 4 and all(min(x['least'], x['leastTris']) >= least for x in cover)
        tried = rows(folder / 'attempts.jsonl')
        said.append(f"{len(windows)} windows of {doc['frames']} frames in {len({w['run'] for w in windows})} starts, one DLL; {len(tried)} blocks tried, {sum(x['status'] != 'VALID' for x in tried)} of them invalid and kept")
        said += [f"{x['pair']}: the ranges and triangles of the cohort mode 7 drew itself: at least {x['least']:.1%} and {x['leastTris']:.1%} in each of {x['windows']} windows" for x in cover]
        said += [f"{x['pair']}: {x['metric']}: saves {x['D']:+.0f} us, 95 % {x['low']:+.0f}..{x['high']:+.0f}, the engine from itself {x['noise']:.0f}" for x in summary if x['metric'] in ('cpuCriticalUs', 'cpuWorkUs', 'gpuFrameUs', 'gpuBusyUs')]
    return ok, said


RULES = dict(things_that_come=things_that_come, by_its_tool=by_its_tool, frozen=frozen, files_kept=files_kept, taxed=taxed, normals_and_motion=normals_and_motion, faults_found=faults_found, own_lists=own_lists, owner_changes=owner_changes, one_owner=one_owner, over_changes=over_changes, with_reasons=with_reasons, alike=alike, alternating=alternating, fewer_triangles=fewer_triangles, agreed=agreed, audited=audited, combinations=combinations, covered=covered, same_picture=same_picture, less_work=less_work, text_has=text_has, tests=tests, soaks=soaks, launches=launches, counted=counted, fewer_cycles=fewer_cycles)


def median(v):
    import statistics
    return statistics.median(v)


WAYS = dict(groups2='режим 7, группы от двух', stock='штатно', stock2='штатно ещё раз', late='замена поздно', groups='режим 7', trees='режим 7 с деревьями', m6x1='режим 6 ×1', m6x2='режим 6 ×2', m6x4='режим 6 ×4', m7x2='режим 7, LOD ×2', m7x4='режим 7, LOD ×4',
            nothing='группы не рисуются вовсе (предел)', coarse='режим 6, ошибка 16 px (предел)')


def gpu_table(path, title):
    r = [x for x in json.loads(path.read_text(encoding='utf-8'))['rows']]
    base = median([x['gpuP50'] for x in r if x['label'] == 'stock'])
    out = [f'**{title}** (`{path.name}`, {len(r)} окон, все)', '', '| Вариант | окон | GPU p50, мс | от штатного | GPU p99, мс | кадров/с |', '|---|---:|---:|---:|---:|---:|']
    for k in dict.fromkeys(x['label'] for x in r):
        w = [x for x in r if x['label'] == k]
        m = median([x['gpuP50'] for x in w])
        out.append(f"| {WAYS.get(k, k)} | {len(w)} | {m:.2f} | {m - base:+.2f} | {median([x['gpuP99'] for x in w]):.2f} | {median([x['fps'] for x in w]):.1f} |")
    return out + ['']


def cpu_table(path, title, value, unit):
    import cpu_work
    by = {}
    for r in rows(path):
        by.setdefault(r['way'], {}).setdefault(r['round'], value(r))
    out = [f'**{title}** (`{path.name}`, {len(by["stock"])} кругов)', '', f'| Вариант | {unit} | от штатного | 95 % |', '|---|---:|---:|---|']
    for k, v in by.items():
        d = [v[n] - by['stock'][n] for n in v if n in by['stock']]
        low, high = cpu_work.interval(d) if k != 'stock' else (0, 0)
        out.append(f'| {WAYS.get(k, k)} | {median(v.values()):.2f} | ' + ('' if k == 'stock' else f'{median(d):+.2f}') + ' | ' + ('' if k == 'stock' else f'{low:+.2f} … {high:+.2f}') + ' |')
    return out + ['']


def path_table(path, title):
    """critical_path.py: what lay on the frames' critical path, and all threads' work, round by round against stock."""
    import cpu_work
    by = {}
    for r in rows(path):
        by.setdefault(r['way'], {})[r['round']] = r
    base = by['stock']
    out = [f'**{title}** (`{path.name}`, {len(base)} кругов, медианы кадров)', '', '| Вариант | критический путь, мс | от штатного | 95 % | ждал ядра | ждал не поток игры | вся работа потоков, мс | от штатного | 95 % | между кадрами |', '|---|---:|---:|---|---:|---:|---:|---:|---|---:|']
    for k, v in by.items():
        cells = []
        for what in ('critical', 'work'):
            d = [v[n][what] - base[n][what] for n in v if n in base]
            low, high = cpu_work.interval(d)
            cells.append(f"{median([x[what] for x in v.values()]):.2f} | " + (' | ' if k == 'stock' else f'{median(d):+.2f} | {low:+.2f} … {high:+.2f}'))
        m = {x: median([r[x] for r in v.values()]) for x in ('ready', 'outside', 'interval')}
        out.append(f"| {WAYS.get(k, k)} | {cells[0]} | {m['ready']:.2f} | {m['outside']:.2f} | {cells[1]} | {m['interval']:.2f} |")
    out.append('')
    for seven, six, name in (('groups', 'm6x1', '×1'), ('m7x2', 'm6x2', '×2')):
        if seven in by and six in by:
            parts = []
            for what, title_ in (('critical', 'критический путь'), ('work', 'вся работа')):
                d = [by[seven][n][what] - by[six][n][what] for n in by[seven] if n in by[six]]
                low, high = cpu_work.interval(d)
                parts.append(f'{title_} {median(d):+.2f} мс (95 % {low:+.2f} … {high:+.2f})')
            out.append(f'Режим 7 против режима 6 того же множителя {name}: ' + ', '.join(parts) + '.')
    return out + ['']


def cost_table(path, title):
    by = {}
    for r in rows(path):
        by.setdefault(r['way'], []).append((sum(s[0] for s in r['stages'].values()) + r['submit']) / (r['ghz'] * 1e6) / r['frames'])
    out = [f'**{title}** (`{path.name}`)', '', '| Вариант | мс на кадр | от штатного |', '|---|---:|---:|']
    return out + [f"| {WAYS.get(k, k)} | {median(v):.2f} | " + ('' if k == 'stock' else f"{median(v) - median(by['stock']):+.2f}") + ' |' for k, v in by.items()] + ['']


def picture_lines(path, title):
    r = rows(path)
    worst = max(r, key=lambda x: x['over12'])
    return f"| {title} | {len(r)} | {sum(x['over12'] == 0 for x in r)} | {median([x['over12'] for x in r]):.4f} % | {worst['over12']:.4f} % ({worst['place'] or 'сохранение'}) | {max(x['solid'] for x in r):.4f} % |"


def series_table(folder):
    """The final series, out of its summary (final_series.py computes it from the frames; the rule `frozen` does so again)."""
    rows_ = json.loads((folder / 'summary.json').read_text(encoding='utf-8'))
    names = dict(cpuCriticalUs='критический путь CPU', cpuWorkUs='работа CPU', gpuFrameUs='кадр GPU', gpuBusyUs='занятость GPU', intervalUs='полный кадр', cpuCriticalUsP99='критический путь CPU, p99', gpuFrameUsP99='кадр GPU, p99', intervalUsP99='полный кадр, p99')
    where = {'S1-0': 'AutoSave-4, режим 0', 'S1-6': 'AutoSave-4, режим 6 ×1', 'S2-0': 'ManualSave-491, режим 0', 'S2-6': 'ManualSave-491, режим 6 ×1'}
    ms = lambda v: f'{v / 1000:.2f}'  # noqa: E731
    out = ['**Финальная серия.** Медианы окон, мс. «Выигрыш» положительный, когда режим 7 быстрее; рядом 95 % интервал и шум A/A.', '', '| Против чего | Что | без режима 7 | режим 7 | выигрыш | 95 % | шум A/A | порог |', '|---|---|---:|---:|---:|---|---:|---|']
    for s in rows_:
        if s['metric'] in names:
            word = '—' if s['passes'] is None else 'выполнен' if s['passes'] else '**не выполнен**'
            out.append(f"| {where[s['pair']]} | {names[s['metric']]} | {ms(s['A'])} | {ms(s['B'])} | {s['D'] / 1000:+.2f} | {s['low'] / 1000:+.2f}…{s['high'] / 1000:+.2f} | {ms(s['noise'])} | {word} |")
    out += ['', '| Против чего | охват: отрисовки, не меньше | треугольники, не меньше | окон |', '|---|---:|---:|---:|']
    out += [f"| {where[s['pair']]} | {s['least']:.1%} | {s['leastTris']:.1%} | {s['windows']} |" for s in rows_ if s['metric'] == 'coverage']
    out += ['', '| Против чего | сторона | кадров | p95, мс | p99,9, мс | 0,1 % low, кадров/с |', '|---|---|---:|---:|---:|---:|']
    out += [f"| {where[s['pair']]} | {'режим 7' if s['side'] == 'B' else 'без него'} | {s['frames']} | {ms(s['p95'])} | {ms(s['p999'])} | {s['low01_fps']} |" for s in rows_ if s['metric'] == 'lows']
    return out + ['']


def measured(e):
    """The fourth question's answer out of the raw files that are there."""
    out = []
    there = lambda *names: [(e / f, t) for f, t in names if (e / f).exists()]  # noqa: E731
    if (e / 'final-series/summary.json').exists():
        out += series_table(e / 'final-series')
    for f, t in there(('stage13/tax-autosave4.jsonl', 'Плагин до всей виртуальной геометрии и нынешний в режиме 0')):
        out += [f'**{t}**, мс на кадр, по четыре запуска в чередующемся порядке:', ''] + [f"- {x.split(': ', 1)[1]}" for x in taxed([f])[1]] + ['']
    for f, t in there(('stage5/ab/final-autosave4.json', 'GPU, AutoSave-4, последняя сборка'), ('stage5/ab/final-manualsave491.json', 'GPU, ManualSave-491, последняя сборка'),
                      ('stage5/ab/v2-autosave4-33-of-36.json', 'GPU, AutoSave-4, более ранняя сборка и прежний разгон'),
                      ('stage5/ab/v2-manualsave491-12-of-36.json', 'GPU, ManualSave-491, то же: серию оборвало зависание в штатном режиме')):
        out += gpu_table(f, t)
    for f, t in there(('stage13/path-autosave4.jsonl', 'Критический путь кадра из событий планировщика, AutoSave-4'), ('stage13/path-manualsave491.jsonl', 'То же, ManualSave-491')):
        out += path_table(f, t)
    work = lambda r: sum(r['threads'].values())  # noqa: E731
    for f, t in there(('stage5/cpu-critical-autosave4.jsonl', 'Время всех потоков игры, AutoSave-4, последняя сборка'), ('stage5/cpu-critical-manualsave491.jsonl', 'То же, ManualSave-491'),
                      ('stage5/cpu-work-autosave4.jsonl', 'Время всех потоков игры, AutoSave-4, более ранняя сборка'), ('stage5/cpu-work-m6-autosave4.jsonl', 'То же, с режимом 6'),
                      ('stage5/cpu-work-manualsave491.jsonl', 'То же, ManualSave-491')):
        out += cpu_table(f, t, work, 'мс на кадр')
    if (e / 'stage5/cpu-critical-autosave4.jsonl').exists():
        out += ['Файлы `cpu-critical-*` названы так по замыслу: глаза просили сделать 480 × 480, чтобы кадр упёрся в процессор. До игры это не дошло, '
                'она рисовала 2080 × 2104 на глаз, и время между кадрами в них одно и то же у всех вариантов. О критическом пути они ничего не говорят; '
                'он снят отдельно, таблицей выше.', '']
    for f, t in there(('stage5/record-cost-autosave4-final.jsonl', 'Запись стадий сцены вместе с отправкой, AutoSave-4'), ('stage5/record-cost-manualsave491-final.jsonl', 'То же, ManualSave-491')):
        out += cost_table(f, t)
    out += ['**Картинка**, мир остановлен; доля точек, которые отличаются больше чем на 12 из 255 во всех повторах съёмки:', '', '| Сравнение | ракурсов | без единого отличия | медиана | худший | пятнами |', '|---|---:|---:|---:|---:|---:|']
    for f, t in (('stage7/frozen-trees.jsonl', 'режим 7 со всем, что он умеет, против штатного'), ('stage7/frozen-trees-null.jsonl', 'штатный против штатного'), ('stage7/frozen-trees-control-16px.jsonl', 'контроль: режим 7 с ошибкой 16 px'),
                 ('stage7/frozen-again.jsonl', 'четыре места ещё по три раза: режим 7'), ('stage7/frozen-again-whole.jsonl', 'они же: режим 7 без деревьев'), ('stage7/frozen-again-null.jsonl', 'они же: штатный против штатного'), ('stage7/downtown-90.jsonl', 'один вид в центре 12 раз: режим 7 с деревьями, без них и штатный'),
                 ('stage2/frozen-x1-off-new.jsonl', 'режим 6 ×1 без цепочек и отсечения против штатного'), ('stage2/frozen-x1-new.jsonl', 'режим 6 ×1: с цепочками и отсечением против без них'), ('stage2/frozen-x2-new.jsonl', 'то же, ×2'), ('stage2/frozen-x4-new.jsonl', 'то же, ×4')):
        if (e / f).exists():
            out.append(picture_lines(e / f, t))
    out += ['', 'Материалы движутся и при остановленном мире: рекламные экраны, подсветка витрин, облака. Поэтому штатный режим отличается и сам от себя. '
            'Там, где режим 7 отличился больше, снимки просмотрены глазами: в центре города это экран с рекламой и цветная подсветка под ним, на «vista» — экраны, в Пустошах — тени облаков на земле.']
    return '\n'.join(out)


def sha(path):
    with path.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


def git(*a):
    return subprocess.run(['git', '-C', str(ROOT), *a], capture_output=True, text=True, encoding='utf-8').stdout.strip()


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--out', type=Path, default=ROOT / 'build/vg-delivery/candidate')
    p.add_argument('--evidence', type=Path, default=ROOT / 'build/vg-delivery')
    a = p.parse_args()
    with (SPEC / 'acceptance.csv').open(encoding='utf-8-sig', newline='') as f:
        gates = list(csv.DictReader(f))
    table = {k: v for k, v in json.loads((HERE / 'status_v2.json').read_text(encoding='utf-8')).items() if not k.startswith('_')}
    unknown = set(table) - {g['id'] for g in gates}
    if unknown:
        raise SystemExit(f'no such checks: {sorted(unknown)}')
    out, wrong = a.out, []
    if out.exists():
        shutil.rmtree(out)
    (out / 'checks').mkdir(parents=True)

    def put(name):
        """The evidence file in the delivery; its path there."""
        src, to = a.evidence / name, out / 'evidence' / name
        if not src.is_file() or not src.stat().st_size:
            raise FileNotFoundError(src)
        to.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, to)
        return 'evidence/' + name
    checks, lines, counts = [], [], {}
    for g in gates:
        t = table.get(g['id'], {})
        status, said = t.get('status', 'OPEN'), []
        roles = {}
        for role in ('proof', 'control', 'raw'):
            try:
                roles[role] = [put(n) for n in t.get(role, [])]
            except FileNotFoundError as e:
                wrong.append(f"{g['id']}: no {role} file {e}")
                roles[role] = []
        if status == 'PASS':
            if not t.get('rules'):
                wrong.append(f"{g['id']}: PASS without a rule")
            for rule in t.get('rules', []):
                try:
                    ok, found = RULES[rule['name']]([a.evidence / n for n in rule['files']], **rule.get('with', {}))
                except (OSError, LookupError, ValueError, TypeError, ArithmeticError) as e:
                    ok, found = False, [f'{type(e).__name__}: {e}']  # (a file that is not there, or is another one)
                said += found
                if not ok:
                    wrong.append(f"{g['id']}: the rule {rule['name']} does not hold: {found}")
            if not all(roles.values()):
                wrong.append(f"{g['id']}: PASS without proof, control and raw data")
        elif status in ('FAIL', 'BLOCKED') and not t.get('why'):
            wrong.append(f"{g['id']}: {status} without a reason")
        counts[status] = counts.get(status, 0) + 1
        entry = dict(id=g['id'], status=status)
        for role, title in (('proof', 'Proof'), ('control', 'Control'), ('raw', 'Raw data')):
            name = f"checks/{g['id']}-{role}.md"
            text = [f"# {g['id']} {title}", '', f"Status: **{status}**", '', f"Asked for: {g['control'] if role == 'control' else g['required']}", '']
            if role == 'proof' and said:
                text += ['Computed again from the raw files by deliver_v2.py:', ''] + [f'- {s}' for s in said] + ['']
            if t.get('what') and role == 'proof':
                text += [t['what'], '']
            if t.get('why') and role != 'raw':
                text += ['Not there, and why: ' + t['why'], '']
            if t.get('commands') and role == 'raw':
                text += ['To do it again:', ''] + [f'    {c}' for c in t['commands']] + ['']
            text += ['Files:', ''] + ([f'- [{n}](../{n}) `{sha(out / n)}`' for n in roles[role]] or ['- none'])
            (out / name).write_text('\n'.join(text) + '\n', encoding='utf-8', newline='\n')
            entry[role] = name
        checks.append(entry)
        short = (t.get('why') or t.get('what') or 'not looked at in this delivery, and nothing is claimed').replace('|', '/').replace('\n', ' ')
        lines.append(f"| {g['id']} | {g['area']} | **{status}** | {short} |")
    if wrong:
        raise SystemExit('the table says more than there is:\n  ' + '\n  '.join(wrong))
    shutil.copy2(a.evidence / 'attempts.jsonl', out / 'attempts-all.jsonl')
    # the final series as it was measured, or nothing: no window, no attempt of it, no interval may be made up
    if (a.evidence / 'final-series/windows.csv').exists():
        shutil.copytree(a.evidence / 'final-series', out, dirs_exist_ok=True)
    head = (HERE / 'report_v2.md').read_text(encoding='utf-8')
    commit = git('rev-parse', 'HEAD')
    _, cpu = less_work([f for n in ('autosave4', 'manualsave491') for k in ('work', 'critical') if (f := a.evidence / f'stage5/cpu-{k}-{n}.jsonl').exists()])
    waiting = [f"- **{s}**: " + ', '.join(g['id'] for g in gates if table.get(g['id'], {}).get('status', 'OPEN') == s) for s in ('FAIL', 'BLOCKED', 'OPEN')]
    head = head.replace('{{measured}}', measured(a.evidence)).replace('{{open}}', '\n'.join(waiting) + '\n\nПочему — в таблице ниже, у каждого ID своя причина.').replace('{{cpu}}', '\n'.join(f'- {x}' for x in cpu))
    turns = [f for n in (1, 2, 3) if (f := a.evidence / f'stage8/alternating-{n}.jsonl').exists()]
    head = head.replace('{{alternating}}', '\n'.join(f'- {x}' for x in alternating(turns)[1]) or '- не проводилась')
    report = head.replace('{{commit}}', commit).replace('{{dirty}}', git('status', '--short', '-uno') or 'clean').replace(
        '{{counts}}', ', '.join(f'{k} {v}' for k, v in sorted(counts.items()))).replace('{{table}}', '\n'.join(['| ID | Area | Status | |', '|---|---|---|---|'] + lines))
    (out / 'report.md').write_text(report, encoding='utf-8', newline='\n')
    files = {f.relative_to(out).as_posix(): sha(f) for f in sorted(out.rglob('*')) if f.is_file()}
    (out / 'delivery.json').write_text(json.dumps(dict(schema='VG-251-v2', commit=commit, files=files, checks=checks), indent=1), encoding='utf-8')
    v = subprocess.run([sys.executable, '-B', '-I', str(SPEC / 'verify.py'), str(out)], capture_output=True, text=True, encoding='utf-8', errors='replace')
    said = (v.stdout + v.stderr).strip()
    (a.evidence / 'verify-v2.log').write_text(f'exit code {v.returncode}\n{said}\n', encoding='utf-8')
    print(f"{out}: {len(files)} files, {sum(f.stat().st_size for f in out.rglob('*') if f.is_file()) / 2**20:.1f} MB; {counts}\nverify.py: exit code {v.returncode}: {said.splitlines()[-1] if said else ''}")


if __name__ == '__main__':
    main()
