"""critical_path.py -- the processor time on a frame's critical path, out of the scheduler's own events, in the running game
(session.py launch first; an elevated shell).

    py -3.13 -B tools/virtual_geometry/critical_path.py [--ways stock,stock2,groups] [--rounds 8] [--seconds 4] --out FILE

"CPU critical" of docs/virtual-geometry-v2 EVIDENCE.md. A round is one trace of all context switches and wake-ups, with the
ways one after another, every other round backwards, the first 1.5 seconds after a switch left out. For every frame
src/critical_path.cpp goes back from its Present to the one before, along whoever was waited for: `critical` is what the
threads on the way ran for, `ready` what they wanted a core for, `outside` what they waited for that is no thread of the game
(the graphics card, a timer), `work` what all threads of the game ran for. The times of the presents are those of the port's
own frame profile, on the same clock. A line a way and round goes to FILE, the frames themselves to FILE.frames.tsv; the
trace is deleted. Before anything is measured the tool shows, with threads whose work is known, that it finds their path."""
import argparse
import collections
import gzip
import json
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import cpu_work
import record_cost
import session

sys.path[:0] = [str(session.ROOT / 'tools/vr_bench')]
import hitch_bench  # noqa: E402

COLUMNS = 'interval critical ready outside unknown work'.split()


def tool():
    for folder in ('build/vg-tools', 'build/vg-critical-path'):
        exe = session.ROOT / folder / 'Release/critical_path.exe'
        if exe.exists():
            return exe
    raise SystemExit('build tools/virtual_geometry first (vg.py build)')


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--ways', default='stock,stock2,groups')
    p.add_argument('--rounds', type=int, default=8)
    p.add_argument('--seconds', type=float, default=4)
    p.add_argument('--out', type=Path, required=True)
    p.add_argument('--tool', type=Path)
    a = p.parse_args()
    exe = a.tool or tool()
    ways = {n: record_cost.ALL['stock' if n == 'stock2' else n] for n in a.ways.split(',')}
    rows, frames_file = [], gzip.open(str(a.out) + '.frames.tsv.gz', 'wt', encoding='utf-8')
    with tempfile.TemporaryDirectory(prefix='vg-critical-') as folder:
        folder = Path(folder)
        test = subprocess.run([exe, 'selftest', folder], capture_output=True, text=True)
        print(test.stdout.strip())
        if test.returncode:
            raise SystemExit('the tool does not find a path that is known')
        g = session.game()
        set_ = lambda n, v: g.set32(session.full('VirtualGeometry' + n), v)  # noqa: E731
        kept = {n: g.u32(session.full('VirtualGeometry' + n)) for n in ('Mode', 'GroupLeast', 'GroupTrees', 'Detail')}
        count = lambda: g.u64('CyberpunkVR_FrameProfileCount')  # noqa: E731
        try:
            for way in ways.values():  # what is made the first time is made now
                for name, v in way.items():
                    set_(name, v)
                time.sleep(6)
            for n in range(a.rounds):
                etl, tags, windows = folder / 'round.etl', folder / 'frames.txt', []
                recorder = subprocess.Popen([exe, 'record', etl], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
                if 'recording' not in recorder.stdout.readline():
                    raise SystemExit('no trace: is this an elevated shell?')
                first = count()
                for way in list(ways)[::1 - n % 2 * 2]:
                    for name, v in ways[way].items():
                        set_(name, v)
                    time.sleep(1.5)
                    begin = hitch_bench.qpc()
                    time.sleep(a.seconds)
                    windows.append((way, begin, hitch_bench.qpc()))
                records = hitch_bench.profile_records(g, first, count())
                said, _ = recorder.communicate('\n')
                if recorder.returncode:
                    raise SystemExit(f'round {n}: the trace is not whole: {said}')
                with tags.open('w') as f:
                    for r in records:
                        way = next((w for w, x, y in windows if x <= r['present'] <= y), None)
                        if way:
                            print(r['present'], round(r['interval'] * 1000), way, file=f)
                print(f'round {n}: {len(records)} frames in the trace', flush=True)
                done = subprocess.run([exe, 'analyse', etl, str(session.pid()), tags, folder / 'out.tsv'], capture_output=True, text=True)
                etl.unlink()
                if done.returncode:
                    raise SystemExit(f'round {n}: {done.stderr}')
                print('  ' + done.stderr.strip().replace('\n', '; '), flush=True)
                by = collections.defaultdict(list)
                for line in (folder / 'out.tsv').read_text().splitlines()[1:]:
                    way, _, *v = line.split('\t')
                    frames_file.write(f'{n}\t{line}\n')
                    by[way].append(([float(x) for x in v[:6]], v[7]))
                for way in ways:
                    v = by[way]
                    if len(v) < 20:
                        raise SystemExit(f'round {n}, {way}: {len(v)} frames: {done.stderr}')
                    threads = collections.Counter()
                    for _, text in v:
                        for part in filter(None, text.split(',')):
                            name, ms = part.rsplit(':', 1)
                            threads[name] += float(ms) / len(v)
                    rows.append(dict(round=n, way=way, frames=len(v), **{k: round(statistics.median(x[0][i] for x in v), 4) for i, k in enumerate(COLUMNS)}, critical_mean=round(statistics.fmean(x[0][1] for x in v), 4),
                                     threads={k: round(t, 3) for k, t in threads.most_common(6)}))
                    with a.out.open('a', encoding='utf-8') as f:
                        f.write(json.dumps(rows[-1]) + '\n')
        finally:
            frames_file.close()
            for name, v in kept.items():
                set_(name, v)
    base = list(ways)[0]
    of = lambda way, k: [r[k] for r in rows if r['way'] == way]  # noqa: E731
    print(f"{'':10}" + ''.join(f'{k:>12}' for k in COLUMNS) + '   on the path')
    for way in ways:
        print(f'{way:10}' + ''.join(f'{statistics.median(of(way, k)):12.3f}' for k in COLUMNS) + '   ' + ', '.join(f'{k} {v}' for k, v in next(r for r in rows if r['way'] == way)['threads'].items()))
    for way in list(ways)[1:]:
        for k in ('critical', 'work', 'interval'):
            d = [y - x for x, y in zip(of(base, k), of(way, k))]
            low, high = cpu_work.interval(d)
            print(f'  {way} - {base}, {k}: {statistics.median(d):+.3f} ms, 95 % {low:+.3f}..{high:+.3f}; rounds {[round(x, 2) for x in d]}')


if __name__ == '__main__':
    main()
