"""mapping.py -- from the engine's packets to the commands of both eyes: mapping.py take --out FOLDER | check FOLDER.

`take` (session.py launch first) writes the port's Stage 1 rows (mode 1, log/vg_mapping.jsonl: every admitted draw with its
span of packets, its command list and that list's generation, its eye and whether one command is for both), twice, with the
single pass put off and on again between the two. `check` holds each of them to the rules of `owners`, then spoils a copy of
it: what a mix of two tasks and a list used anew under its old number would look like has to be refused. (Draws the engine
records for each eye by itself do not come past the port's observer: that way is not shown here.) Exit code 1: a rule did not
hold, or a control passed."""
import argparse
import copy
import gzip
import json
import shutil
import sys
import time
from collections import Counter, defaultdict
from pathlib import Path

WAYS = {'one pass': (1, None), 'one again': (1, None)}


def read(path):
    path = Path(path)
    text = gzip.decompress(path.read_bytes()).decode('utf-8') if path.suffix == '.gz' else path.read_text(encoding='utf-8')
    return [json.loads(x) for x in text.splitlines() if x.startswith('{')]


def owners(rows):
    """What is wrong with the rows, and what they are made of. The first and the last frame may be cut: no counts of them."""
    wrong, spans, lists = [], {}, {}
    for r in rows:
        of = tuple(r[k] for k in ('frame', 'list', 'gen', 'node', 'stage', 'side', 'spanBegin', 'spanEnd'))
        if spans.setdefault(r['spanSeq'], of) != of:
            wrong.append(f"span {r['spanSeq']} is of two tasks: {spans[r['spanSeq']]} and {of}")
        if lists.setdefault((r['list'], r['gen']), r['frame']) != r['frame']:
            wrong.append(f"list {r['list']} generation {r['gen']} is of frames {lists[r['list'], r['gen']]} and {r['frame']}")
    frames = sorted({r['frame'] for r in rows})
    by = defaultdict(lambda: defaultdict(Counter))
    for r in rows:
        if frames[0] < r['frame'] < frames[-1]:
            who = 'both' if r['singlePass'] else ('left', 'right')[r['side'] == 1]
            by[r['frame'], r['stage']][who][r['ib'], r['startIdx'], r['baseVtx'], r['idxCount'], r['instCount'], r['startInst']] += 1
    ways = Counter()
    for (frame, stage), who in by.items():
        if who['left'] != who['right']:
            lost = sum(((who['left'] - who['right']) + (who['right'] - who['left'])).values())
            wrong.append(f'frame {frame} stage {stage}: {lost} draws of one eye alone')
        twice = sum((who['both'] & who['left']).values())
        if twice:
            wrong.append(f'frame {frame} stage {stage}: {twice} draws both in one command and in two')
        ways['split' if who['both'] and who['left'] else 'one' if who['both'] else 'two'] += 1
    return wrong, dict(rows=len(rows), frames=len(frames), spans=len(spans), lists=len(lists), stages_by_way=dict(ways),
                       both=sum(sum(w['both'].values()) for w in by.values()), left=sum(sum(w['left'].values()) for w in by.values()), right=sum(sum(w['right'].values()) for w in by.values()))


def spoil(rows, how):
    rows = copy.deepcopy(rows)
    seqs = list(dict.fromkeys(r['spanSeq'] for r in rows))
    if how == 'two tasks mixed':  # a task writes its draws under the number of another
        a, b = seqs[len(seqs) // 3], seqs[len(seqs) // 3 + 1]
        for r in rows:
            if r['spanSeq'] == b:
                r['spanSeq'] = a
    elif how == 'a list used anew under its old generation':
        a = rows[len(rows) // 4]
        b = next(r for r in rows if r['frame'] > a['frame'])
        for r in rows:
            if (r['list'], r['gen']) == (b['list'], b['gen']):
                r['list'], r['gen'] = a['list'], a['gen']
    elif how == "one eye's draw lost":
        frames = sorted({r['frame'] for r in rows})
        k = next(i for i, r in enumerate(rows) if frames[0] < r['frame'] < frames[-1] and not r['singlePass'])
        del rows[k]
    elif how == 'a draw for both eyes and for one':
        frames = sorted({r['frame'] for r in rows})
        k = next(i for i, r in enumerate(rows) if frames[0] < r['frame'] < frames[-1] and r['singlePass'])
        for side in (0, 1):
            rows.append(dict(rows[k], singlePass=0, side=side, spanSeq=10**9 + side, gen=10**9 + side))
    return rows


def check(folder):
    ok, said = True, []

    def say(good, text):
        nonlocal ok
        ok &= good
        said.append(('ok      ' if good else 'FAILED  ') + text)
    for name in WAYS:
        path = folder / f'{name.replace(" ", "-")}.jsonl.gz'
        rows = read(path)
        wrong, made = owners(rows)
        has = (made['both'] > 0, made['left'] > 0)
        want = {'one pass': (True, False), 'one again': (True, False), 'two passes': (False, True)}.get(name, (True, True))
        say(not wrong and has == want, f'{name}: {json.dumps(made)}' + ''.join(f'\n          {w}' for w in wrong[:6]))
        for how in ('two tasks mixed', 'a list used anew under its old generation', "one eye's draw lost", 'a draw for both eyes and for one'):
            if (how == "one eye's draw lost" and not has[1]) or (how == 'a draw for both eyes and for one' and not has[0]):
                continue
            w = owners(spoil(rows, how))[0]
            say(len(w) > len(wrong), f'{name}, {how}: {"refused: " + w[-1] if w else "NOT SEEN"}')
    said.append('every draw has one owner, and no other set of rows is taken for such' if ok else 'IT DOES NOT HOLD')
    print('\n'.join(said))
    (folder / 'check.log').write_text('\n'.join(said) + '\n', encoding='utf-8')
    return ok


def take(folder, tries):
    import run_acceptance as acc
    import session
    folder.mkdir(parents=True, exist_ok=True)
    g, one = session.game(), 'CyberpunkVR_SinglePass'
    was, kept = g.u32(one), acc.VG_MAPPING_FILE.with_suffix('.owners')
    if kept.exists():
        raise SystemExit(f'{kept} is there: a run that did not put it back; rename it yourself')
    if acc.VG_MAPPING_FILE.exists():
        shutil.copy2(acc.VG_MAPPING_FILE, kept)
    try:
        g.set32('CyberpunkVR_VirtualGeometryCompatFlags', 1)
        g.set32('CyberpunkVR_VirtualGeometryMode', 1)
        for name, (first, then) in WAYS.items():
            for n in range(tries):
                g.set32(one, 0)
                time.sleep(3)
                g.set32(one, first)
                time.sleep(8)
                acc.VG_MAPPING_FILE.unlink(missing_ok=True)
                g.set32('CyberpunkVR_VirtualGeometryMappingDump', 1)
                if then is not None:
                    time.sleep(.01 * (n % 12))
                    g.set32(one, then)
                end = time.monotonic() + 15
                while not acc.VG_MAPPING_FILE.exists() and time.monotonic() < end:
                    time.sleep(.1)
                size = -1  # (it is still being written)
                while acc.VG_MAPPING_FILE.exists() and size != (size := acc.VG_MAPPING_FILE.stat().st_size):
                    time.sleep(1)
                rows = read(acc.VG_MAPPING_FILE) if acc.VG_MAPPING_FILE.exists() else []
                made = owners(rows)[1] if rows else {}
                if rows and (then is None or made['both'] and made['left']):
                    break
            print(name, 'try', n + 1, made, flush=True)
            if rows:
                (folder / f'{name.replace(" ", "-")}.jsonl.gz').write_bytes(gzip.compress(acc.VG_MAPPING_FILE.read_bytes(), mtime=0))
    finally:
        g.set32(one, was)
        acc.reset_vg_controls(g)
        g.set32('CyberpunkVR_VirtualGeometryCompatFlags', 0)
        acc.VG_MAPPING_FILE.unlink(missing_ok=True)
        if kept.exists():
            kept.rename(acc.VG_MAPPING_FILE)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('step', choices=('take', 'check'))
    p.add_argument('folder', type=Path)
    p.add_argument('--tries', type=int, default=3)
    a = p.parse_args()
    if a.step == 'take':
        take(a.folder, a.tries)
    sys.exit(0 if check(a.folder) else 1)


if __name__ == '__main__':
    main()
