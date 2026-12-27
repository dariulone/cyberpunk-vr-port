"""test_deliver_v2.py -- the rules of deliver_v2.py against evidence that is not what it says: every one has to be refused.

    py -3.13 -B tools/virtual_geometry/test_deliver_v2.py [--evidence build/vg-delivery] [--out FILE]

The raw files that are there are copied and changed one way at a time: the control taken out, an eye without a picture, a part
of a window for the whole, a frame that differs elsewhere, a run that stopped early, a launch that died, a test that is not
there any more, last week's delivery. The files as they are have to pass first. Exit code 1: a change went unnoticed."""
import argparse
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

import deliver_v2 as d


def ids():
    import csv
    with (d.SPEC / 'acceptance.csv').open(encoding='utf-8-sig', newline='') as f:
        return [g['id'] for g in csv.DictReader(f)]


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--evidence', type=Path, default=d.ROOT / 'build/vg-delivery')
    p.add_argument('--out', type=Path)
    a = p.parse_args()
    said, wrong = [], 0
    work = Path(tempfile.mkdtemp(prefix='vg-mutations-'))

    def check(rule, name, change, how, **with_):
        """`change` makes other rows of the file's rows; None: the file as it is, which has to pass. A rule that asks for more
        than one file gets them all, each of them changed."""
        nonlocal wrong
        names = name if isinstance(name, tuple) else (name,)
        name, sources = names[0], [a.evidence / n for n in names]
        if not all(x.exists() for x in sources):
            wrong += 1
            said.append(f'SKIPPED  {rule}: {name} is not there')
            return
        paths = sources
        if change is not None:
            paths = [work / x.name for x in sources]
            for source, to in zip(sources, paths):
                text = source.read_text(encoding='utf-8')
                new = change(text) if change.__code__.co_varnames[0] == 'text' else ''.join(json.dumps(r) + '\n' for r in change([json.loads(x) for x in text.splitlines() if x.startswith('{')]))
                to.write_text(new, encoding='utf-8')
        try:
            ok, _ = d.RULES[rule](paths, **with_)
        except (KeyError, IndexError, ValueError, ZeroDivisionError, StopIteration) as e:
            ok = False
            how += f' ({type(e).__name__})'
        good = ok == (change is None)
        wrong += not good
        said.append(f"{'ok      ' if good else 'UNNOTICED'} {rule}: {name}: {how}: {'passes' if ok else 'refused'}")

    def each(f):
        def change(rows):
            for r in rows:
                f(r)
            return rows
        return change
    proof = 'stage8/proof-final-autosave4.jsonl'
    shown = lambda r: 'stage' in r and not r['control']  # noqa: E731

    def one_eye(r):
        if 'stage' in r:
            r['targets_different_left_right'] = [[x, left, 0] for x, left, _ in r['targets_different_left_right']]

    def elsewhere(rows):
        r = next(r for r in rows if shown(r) and not r['different'])
        r['different'], r['first'] = 1, dict(target=0, row=5, word=6, engine='3A000000', groups='3A000001')
        return rows

    def blind(r):
        if 'stage' in r and r['control']:
            r['different'] = 0
    check('same_picture', proof, None, 'as it is')
    check('same_picture', proof, lambda rows: [r for r in rows if 'stage' in r and not r['control']], 'its controls taken out')
    check('same_picture', proof, lambda rows: [r for r in rows if not (r.get('stage') == 6 and r['control'])], 'the control of one stage taken out')
    check('same_picture', proof, each(blind), 'controls that find nothing')
    check('same_picture', proof, each(one_eye), 'nothing drawn in the right eye')
    check('same_picture', proof, lambda rows: [r for i, r in enumerate(rows) if not shown(r) or i % 3], 'every third frame missing')
    check('same_picture', proof, lambda rows: [r for k in (3, 6) for r in [x for x in rows if x.get('stage') == k and not x['control']][:119] + [x for x in rows if x.get('stage') == k and x['control']]], '119 frames for the window')
    check('same_picture', proof, elsewhere, 'one bit of one word elsewhere')
    turns = 'stage8/alternating-1.jsonl'

    def one_differs(rows):
        r = next(r for r in rows if not r['twice'])
        r['different'], r['first'] = 1, dict(target=0, row=5, word=6, engine='3A000000', groups='3A000001')
        return rows
    check('alternating', turns, None, 'as it is')
    check('alternating', turns, one_differs, 'one frame of the groups that differs')
    check('alternating', turns, lambda rows: [r for r in rows if r['twice'] or r['round'] < 7], 'a round of the groups left out')
    check('alternating', turns, lambda rows: [r for r in rows if r['twice']], 'the engine drawn twice alone')
    check('counted', proof, None, 'as it is', more_than_0=['clusters_hidden'], inside='cuts')
    check('counted', proof, each(lambda r: r.get('cuts', {}).update(clusters_hidden=0)), 'nothing hidden', more_than_0=['clusters_hidden'], inside='cuts')
    work_file = 'stage5/cpu-work-autosave4.jsonl'
    swap = dict(groups='stock', stock='groups')
    check('less_work', work_file, None, 'as it is')
    check('less_work', work_file, each(lambda r: r.update(way=swap.get(r['way'], r['way']))), 'stock and groups in each other\'s place')
    check('less_work', work_file, each(lambda r: r.update(way={'groups': 'stock2', 'stock2': 'groups'}.get(r['way'], r['way']))), 'stock said to be groups')
    cost = 'stage5/record-cost-autosave4-v2.jsonl'
    check('fewer_cycles', cost, None, 'as it is')
    check('fewer_cycles', cost, each(lambda r: r.update(way=dict(late='groups', groups='late').get(r['way'], r['way']))), 'the late replacement said to be the groups')
    soak = 'stage12/soak-mode7.jsonl'
    check('soaks', soak, None, 'as it is')
    check('soaks', soak, lambda rows: rows[:-1], 'without its end')
    check('soaks', soak, lambda rows: rows[:-1] + [dict(rows[-1], seconds=900)], '15 minutes for 30')
    check('soaks', soak, lambda rows: rows[:-1] + [dict(rows[-1], why='no new frame for two seconds')], 'a game that stood still')
    check('soaks', soak, lambda rows: rows[:-1] + [dict(rows[-1], failures=[0, 0, 3])], 'draws by rows that were not there')
    check('soaks', soak, lambda rows: rows[:-1] + [dict(rows[-1], grown=dict(rows[-1]['grown'], card_mb=2000))], 'two gigabytes of the card\'s memory more')
    launches = 'stage12/launches-mode7.jsonl'
    check('launches', launches, None, 'as it is')
    check('launches', launches, lambda rows: rows[:9], '9 for 10')
    check('launches', launches, lambda rows: rows[:-1] + [dict(rows[-1], alive=False)], 'one that died')
    log = 'stage0/tests-current.log'
    name = 'every_difference_in_state_ends_a_group'
    check('tests', log, None, 'as it is', passed=[name])
    check('tests', log, lambda text: '\n'.join(x for x in text.splitlines() if name not in x), 'a test that is not there', passed=[name])
    check('tests', log, lambda text: text.replace(f'{name} ... ok', f'{name} ... FAILED'), 'a test that failed', passed=[name])
    check('tests', log, lambda text: text.replace('0 failed', '1 failed'), 'another one that failed', passed=[name])
    audit = 'stage3/audit-autosave4.jsonl'
    check('audited', audit, None, 'as it is')
    check('audited', audit, lambda rows: rows[:1], 'without rows lost on purpose')
    check('audited', audit, lambda rows: [dict(rows[0], differ=1)] + rows[1:], 'a row that differed')
    cover = 'stage5/coverage-autosave4.jsonl'
    check('covered', cover, None, 'as it is')
    check('covered', cover, lambda rows: [r for r in rows if r['over'] != 'executed'], 'what could be for what was drawn')
    drawn = lambda f: lambda rows: [dict(r, **{k: f(r[k]) for k in ('commands a frame', 'triangles a frame')}) if r['over'] == 'executed' else r for r in rows]  # noqa: E731
    check('covered', cover, drawn(lambda n: n * .94), 'a few things fewer drawn: under half')
    check('covered', cover, drawn(lambda n: 0), 'everything the engine\'s')
    check('covered', cover, drawn(lambda n: 2 * n), 'each eye counted by itself')
    check('covered', cover, lambda rows: [dict(r, counts=dict(r['counts'], plain=r['counts']['plain'] - 300)) if 'counts' in r else r for r in rows], 'what was not ready left out of the cohort')
    check('fewer_triangles', proof, None, 'as it is')
    check('fewer_triangles', proof, each(lambda r: r.get('cuts', {}).update(triangles_left=r.get('cuts', {}).get('triangles', 0))), 'every triangle drawn')
    check('fewer_triangles', proof, each(lambda r: r.get('cuts', {}).update(clusters_coarser=1)), 'a coarser cluster among them')
    combos = 'stage2/combos-autosave4.jsonl'
    check('combinations', combos, None, 'as it is')
    check('combinations', combos, lambda rows: [r for r in rows if r['times'] != 2], 'a multiplier left out')
    check('combinations', combos, lambda rows: [dict(r, reduced=0) if r['chains'] else r for r in rows], 'chains that change nothing')
    quality = 'stage7/quality-autosave4.jsonl'
    of7 = lambda r: 'eyes' in r and not r['fault'] and r['what'].startswith('at rest')  # noqa: E731
    check('normals_and_motion', quality, None, 'as it is')
    check('normals_and_motion', quality, each(lambda r: r['eyes'][1]['normals'].update(p99=5.2) if of7(r) else None), 'normals 5.2 degrees off, in one eye')
    check('normals_and_motion', quality, each(lambda r: r['eyes'][1]['normals'].update(pixels=0) if of7(r) else None), 'an empty mask')
    check('normals_and_motion', quality, each(lambda r: r.update(cameras_apart=1e-4) if of7(r) else None), 'cameras that are not the same')
    check('normals_and_motion', quality, lambda rows: [r for r in rows if r.get('fault') != 'normal'], 'turned normals not tried')
    check('normals_and_motion', quality, lambda rows: [r for r in rows if r['view'] != '180,0'], 'a view left out')
    check('normals_and_motion', quality, each(lambda r: r['motion'].update(off_p99=.4) if r['what'] == 'motion, mode 7' else None), 'motion vectors 0.4 px off')

    def in_a_pair(f, what='turning'):
        """The last eye of the first pair of a situation."""
        def change(rows):
            f(next(r for r in rows if r['what'] == what and not r['fault'])['pair']['eyes'][1])
            return rows
        return change
    for name in ('stage7/within-manualsave491.jsonl', 'stage7/within-districts.jsonl'):
        check('by_its_tool', name, None, 'as it is', tool='within_frame')
        check('by_its_tool', name, in_a_pair(lambda e: e['outline'].update(max=1.42)), 'an outline farther off than a pixel, in one eye of one pair', tool='within_frame')
        check('by_its_tool', name, in_a_pair(lambda e: e['disparity'].update(p99=.51)), 'a disparity over the limit', tool='within_frame')
        check('by_its_tool', name, in_a_pair(lambda e: e.update(holes=1)), 'a hole of a pixel', tool='within_frame')
        check('by_its_tool', name, in_a_pair(lambda e: e['thin'].update(lost=1), 'mode 0 to 7'), 'a pixel of a wire lost', tool='within_frame')
        check('by_its_tool', name, in_a_pair(lambda e: e['outline'].update(pixels=0)), 'an empty mask', tool='within_frame')
        check('by_its_tool', name, lambda rows: [r for r in rows if r['fault'] != 'wire'], 'a fault that was not tried', tool='within_frame')
        check('by_its_tool', name, lambda rows: [r for r in rows if r['what'] != 'mode 0 to 7'], 'the first frames left out', tool='within_frame')
    check('by_its_tool', 'stage7/within-districts.jsonl', lambda rows: [[e.update(depths_unlike=0) for e in r['pair']['eyes']] and r if 'pair' in r else r for r in rows], 'nothing in it that is not the engine\'s', tool='within_frame')
    faults = 'stage4/controls-autosave4.jsonl'
    check('faults_found', faults, None, 'as it is')
    check('faults_found', faults, lambda rows: [r for r in rows if r['name'] != 'the right eye moved by 1'], 'one pixel not tried')
    check('faults_found', faults, each(lambda r: r.update(different=0) if r['name'] == 'one triangle lost' else None), 'a lost triangle not seen')
    check('faults_found', faults, each(lambda r: r['first'].update(target=0) if r['name'] == 'one bit of target 3' else None), 'the bit found elsewhere')
    check('faults_found', faults, lambda rows: [r for r in rows if r['name'] != 'the engine last'], 'what is drawn behind the groups not looked at')
    owned = 'owned/autosave4/windows.jsonl'
    of = lambda case, **v: each(lambda r: r.update({k: x(r) if callable(x) else x for k, x in v.items()}) if r['case'] == case else None)  # noqa: E731
    check('own_lists', owned, None, 'as it is')
    check('own_lists', owned, of('exact', issuedTris=lambda r: r['issuedTris'] - 1), 'a triangle fewer')
    check('own_lists', owned, of('exact', wrongOwner=1), 'a range of another owner')
    check('own_lists', owned, of('force', executed=5, stock=lambda r: r['stock'] - 5), 'refused, and drawn')
    check('own_lists', owned, of('replay', matched=lambda r: r['matched'] - 1), 'a replay that differs')
    check('own_lists', owned, of('exact', last=lambda r: r['last'] + 1), 'a frame left out')
    second = 'owned/manualsave491/windows.jsonl'
    check('own_lists', second, None, 'as it is')
    check('own_lists', second, of('exact', executed=lambda r: r['executed'] - 300, stock=lambda r: r['stock'] + 300), 'three hundred ranges that were not the port\'s')
    check('own_lists', second, of('exact', stock=0, executed=lambda r: r['eligible'] - 1), 'a range nobody drew')
    circle = 'owned/autosave4/cycle.jsonl'
    check('owner_changes', circle, None, 'as it is')
    check('owner_changes', circle, lambda rows: rows[:40] + rows[41:], 'a frame left out')
    check('owner_changes', circle, lambda rows: [dict(r, stock=r['stock'] + 1) if i == len(rows) // 3 else r for i, r in enumerate(rows)], 'a range with two owners')
    check('owner_changes', circle, lambda rows: rows[:len(rows) // 2], 'half of the circle')
    check('owner_changes', circle, lambda rows: [dict(rows[-1], frame=rows[0]['frame'] - 1, stock=0, executed=rows[-1]['eligible'])] + rows, 'a frame of the mode before')

    def divided(rows):
        i = next(i for i in range(30, len(rows)) if rows[i]['stock'] and rows[i - 1]['executed'])
        rows[i]['stock'], rows[i]['executed'] = rows[i]['eligible'] - 300, 300
        return rows
    check('owner_changes', circle, divided, 'a frame divided between the two')
    check('owner_changes', circle, lambda rows: rows + [dict(r, frame=rows[-1]['frame'] + 1 + i) for i, r in enumerate(rows[-60:-30])], 'something more behind the circle')
    changes = 'stage8/transitions-autosave4.jsonl'
    check('over_changes', changes, None, 'as it is')
    check('over_changes', changes, lambda rows: [r for r in rows if r.get('event', r.get('of')) != 'away'], 'without the way back from far away')
    wrong_bit = lambda word, row, bits: dict(different=1, first=dict(target=0, word=word, row=row, engine='3A000000', groups=f'{0x3A000000 ^ bits:08X}'))  # noqa: E731
    spoil = lambda every, how: lambda rows: [dict(r, **how) if 'of' in r and i % every == 7 else r for i, r in enumerate(rows)]  # noqa: E731
    check('over_changes', changes, spoil(3000, wrong_bit(658, 513, 0x800)), 'a frame that differs by another bit')
    check('over_changes', changes, spoil(3000, wrong_bit(659, 513, 0x400)), 'the card\'s bit at another place')
    check('over_changes', changes, spoil(3000, dict(wrong_bit(658, 513, 0x400), different=2)), 'the card\'s bit and one more')
    check('over_changes', changes, spoil(300, wrong_bit(658, 513, 0x400)), 'the card\'s bit too often')
    check('over_changes', changes, lambda rows: [r for i, r in enumerate(rows) if 'event' in r or i % 50], 'frames left out')
    come = 'stage8/arrivals-autosave4.jsonl', 'stage8/arrivals-manualsave491.jsonl'
    head = lambda name, f: each(lambda r: f(r) if r.get('event') == name else None)  # noqa: E731
    check('things_that_come', come, None, 'as they are')
    check('things_that_come', come, head('arrivals', lambda r: r['written'].update(given_after_chosen=1)), 'a place changed for the same frame after it had been chosen by')
    check('things_that_come', come, head('arrivals', lambda r: r['written'].update(whole_written=0)), 'nothing that came within a frame')
    check('things_that_come', come, lambda rows: [dict(r, **dict(wrong_bit(5, 6, 1), different=9)) if r.get('of') == 'arrivals' and i % 700 == 0 else r for i, r in enumerate(rows)], 'a frame that differs')
    check('things_that_come', come, lambda rows: [dict(r, **wrong_bit(658, 513, 0x400)) if r.get('of') == 'arrivals-as-before' and r['different'] else r for r in rows], 'a control that shows nothing but the card\'s bit')
    check('things_that_come', come, lambda rows: [dict(r, different=0) if r.get('of') == 'arrivals-as-before' else r for r in rows], 'a control that shows nothing')
    check('things_that_come', come, lambda rows: [r for r in rows if r.get('event', r.get('of')) != 'arrivals-as-before'], 'without the control')
    why = 'stage1/reasons.jsonl'
    check('with_reasons', why, each(lambda r: r['reasons'].pop('instances', 0)), 'a reason that was not counted')
    kept = 'stage3/cache-live.jsonl'
    launch = lambda name, f: each(lambda r: f(r) if r['launch'] == name else None)  # noqa: E731
    check('files_kept', kept, None, 'as it is')
    check('files_kept', kept, launch('cold', lambda r: r.update(waiting_at_most=65)), 'one too many waiting')
    check('files_kept', kept, launch('warm', lambda r: r.update(written_over=1)), 'a file written over that was whole')
    check('files_kept', kept, launch('spoilt', lambda r: r.update(made_again_the_same=r['made_again_the_same'] - 1)), 'one made again that is another')
    check('files_kept', kept, launch('spoilt', lambda r: r['window'].update(two_owners=1)), 'a frame with two owners')
    looks = 'stage10/gaze-samples.jsonl'
    of_look = lambda name, f: each(lambda r: f(r) if r['look'] == name else None)  # noqa: E731
    check('by_its_tool', looks, None, 'as it is', tool='gaze')
    check('by_its_tool', looks, of_look('left', lambda r: r.update(coarser=0)), 'a look that changes nothing', tool='gaze')
    check('by_its_tool', looks, of_look('no new sample', lambda r: r.update(used_for_ms=400)), 'a sample used for 400 ms', tool='gaze')
    check('by_its_tool', looks, of_look('a blink', lambda r: r.update(sources=[1])), 'a blink taken for a look', tool='gaze')
    nearer = 'stage2/finer-autosave4.jsonl'
    of_way = lambda name, f: each(lambda r: f(r) if r['way'] == name else None)  # noqa: E731
    check('by_its_tool', nearer, None, 'as it is', tool='finer')
    check('by_its_tool', nearer, of_way('x2', lambda r: r.update(outline_pixels_off=10 ** 6)), 'x2 farther off', tool='finer')
    check('by_its_tool', nearer, of_way('x1, chains', lambda r: r.update(outline_pixels_off=0, depths_other=0)), 'made simpler and said to be nearer', tool='finer')
    passes = 'stage7/passes-autosave4.jsonl'
    of_event = lambda name, f: each(lambda r: f(r) if r['event'] == name else None)  # noqa: E731
    check('by_its_tool', passes, None, 'as it is', tool='passes')
    check('by_its_tool', passes, of_event('districts', lambda r: r.update(two_details=1)), 'one chunk of two details', tool='passes')
    check('by_its_tool', passes, of_event('turning', lambda r: r.update(with_errors=0)), 'nothing was let have errors', tool='passes')
    check('by_its_tool', passes, of_event('a stage taken-as-before', lambda r: r.update(two_details=0)), 'the control finds nothing', tool='passes')
    check('by_its_tool', passes, of_event('a stage taken', lambda r: r.update(bans=0)), 'the stage stayed the port\'s', tool='passes')
    # the final series is a folder: one file of it is changed at a time
    series = a.evidence / 'final-series'

    def folder(name, change, how):
        nonlocal wrong
        if not (series / 'windows.csv').exists():
            wrong += 1
            said.append('SKIPPED  frozen: final-series is not there')
            return
        copy = work / 'series'
        if not copy.exists():
            shutil.copytree(series, copy)
        if name:
            name = name(copy) if callable(name) else name
            (copy / name).write_bytes(change((copy / name).read_text(encoding='utf-8')).encode('utf-8'))
        try:
            ok, _ = d.RULES['frozen']([copy / 'plan.json'])
        except (KeyError, IndexError, ValueError, ZeroDivisionError, StopIteration, FileNotFoundError) as e:
            ok = False
            how += f' ({type(e).__name__})'
        good = ok == (name is None)
        wrong += not good
        said.append(f"{'ok      ' if good else 'UNNOTICED'} frozen: {name or 'final-series'}: {how}: {'passes' if ok else 'refused'}")
        if name:
            shutil.copy2(series / name, copy / name)

    def of_a_row(change):
        def f(text):
            lines = text.splitlines()
            n = next(i for i, x in enumerate(lines) if x.startswith('{') and json.loads(x)['status'] == 'VALID')
            return '\n'.join(lines[:n] + change(lines[n]) + lines[n + 1:]) + '\n'
        return f

    def slower(text):
        """The processor's critical path of every frame of a window 1 ms shorter."""
        import final_series
        k = final_series.FRAME.index('cpuCriticalUs')
        lines = [x.split(',') for x in text.splitlines()]
        return '\n'.join(','.join(r if i == 0 else [*r[:k], str(int(r[k]) - 1000), *r[k + 1:]]) for i, r in enumerate(lines)) + '\n'
    folder(None, None, 'as it is')
    folder('plan.json', lambda text: text.replace('"frames": 450', '"frames": 300'), 'a shorter window after the plan was frozen')
    folder('attempts.jsonl', of_a_row(lambda x: []), 'a block left out')
    folder('windows.csv', lambda text: '\n'.join(text.splitlines()[:-1]) + '\n', 'a window left out')
    folder(lambda copy: json.loads((copy / 'summary.json').read_text(encoding='utf-8')) and next((copy / 'frames').glob('*')).relative_to(copy).as_posix(), slower, 'the frames of a window made faster')
    folder('summary.json', lambda text: text.replace('"passes": false', '"passes": true'), 'what failed said to have passed')
    # another delivery's evidence, and none
    old = d.ROOT / 'docs/virtual-geometry-v2/build/review-homepc-vg-33ab47de/candidate'
    (work / 'nothing').mkdir()
    for what, folder in (('no evidence at all', work / 'nothing'), ('the delivery of 33ab47de as evidence', old)):
        r = subprocess.run([sys.executable, '-B', str(d.HERE / 'deliver_v2.py'), '--evidence', str(folder), '--out', str(work / 'out')], capture_output=True, text=True, encoding='utf-8', errors='replace')
        good = folder.is_dir() and r.returncode != 0 and 'more than there is' in r.stderr
        wrong += not good
        said.append(f"{'ok      ' if good else 'UNNOTICED'} deliver_v2.py: {what}: exit code {r.returncode}")
    r = subprocess.run([sys.executable, '-B', '-I', str(d.SPEC / 'verify.py'), str(old)], capture_output=True, text=True, encoding='utf-8', errors='replace')
    good = old.is_dir() and r.returncode != 0
    wrong += not good
    said.append(f"{'ok      ' if good else 'UNNOTICED'} the task's verify.py: the delivery of 33ab47de: exit code {r.returncode}: {(r.stdout + r.stderr).strip().splitlines()[-1]}")
    # the report 465afcd1 brought, as a delivery and as evidence
    first = work / 'first-report'
    first.mkdir()
    text = subprocess.run(['git', '-C', str(d.ROOT), 'show', '465afcd1:docs/virtual-geometry-implementation-report.md'], capture_output=True).stdout
    (first / 'report.md').write_bytes(text)
    (first / 'delivery.json').write_text(json.dumps(dict(schema='VG-251-v2', commit='465afcd1c2fb29122fa9d527959dbcfc6c9efef2', files={'report.md': d.sha(first / 'report.md')}, checks=[dict(id=k, status='PASS', proof='report.md', control='report.md', raw='report.md') for k in ids()])), encoding='utf-8')
    for name, call in (("the task's verify.py", ['-I', str(d.SPEC / 'verify.py'), str(first)]), ('deliver_v2.py', [str(d.HERE / 'deliver_v2.py'), '--evidence', str(first), '--out', str(work / 'out')])):
        r = subprocess.run([sys.executable, '-B', *call], capture_output=True, text=True, encoding='utf-8', errors='replace')
        good = len(text) > 1000 and r.returncode != 0
        wrong += not good
        said.append(f"{'ok      ' if good else 'UNNOTICED'} {name}: the report of 465afcd1 with PASS written everywhere: exit code {r.returncode}: {((r.stdout + r.stderr).strip().splitlines() or [''])[-1][:160]}")
    said.append(f'{wrong} checks did not hold' if wrong else 'every change was refused, and every file as it is passes')
    shutil.rmtree(work)
    print(*said, sep='\n')
    if a.out:
        a.out.write_text('\n'.join(said) + '\n', encoding='utf-8')
    sys.exit(1 if wrong else 0)


if __name__ == '__main__':
    main()
