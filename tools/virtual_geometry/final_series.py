"""final_series.py -- the final series of docs/virtual-geometry-v2 (EVIDENCE.md 5, CHECK.md): modes 0 and 6 against 7, frame by
frame.

    py -3.13 -B tools/virtual_geometry/final_series.py pilot         three blocks of every pair, in a folder of their own:
                                                                     whether the instruments hold; no part of the series
    py -3.13 -B tools/virtual_geometry/final_series.py plan          the plan, once, before anything of it is measured
    py -3.13 -B tools/virtual_geometry/final_series.py run           what the plan still lacks, start after start (hours)
    py -3.13 -B tools/virtual_geometry/final_series.py tables        windows.csv, ci.json, summary.json out of the raw frames

Everything is in build/vg-delivery/final-series. The plan names the build, the scenes, the three profiles (files of their own),
the order and every rule by which a window counts; `run` refuses another build or a changed plan. A block is four whole
windows in one process, ABBA or BAAB; a window that does not count costs its block, which is taken again under a new id, and
the old one stays in attempts.jsonl.

Of every frame: `cpuCriticalUs`, `cpuWorkUs` out of the scheduler's events (critical_path.cpp); `gpuFrameUs` from the first
beginning to the last end of what the frame gave to any queue, `gpuBusyUs` the union of those (cvr-gpu queue_timeline.rs, the
port's own lists too); the ranges out of the port's frame rows (virtual_geometry/frames.rs). They are brought together by the
clock of the presents. Nothing is left out for being slow."""
import argparse
import bisect
import csv
import hashlib
import json
import os
import random
import statistics
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import session

sys.path[:0] = [str(session.ROOT / 'tools/vr_bench')]
import hitch_bench  # noqa: E402
import vr_bench  # noqa: E402

OUT = session.ROOT / 'build/vg-delivery/final-series'
SCENES = ('AutoSave-4', 'ManualSave-491')
PAIRS = ('S1-0', 'S1-6', 'S2-0', 'S2-6')
FRAMES, BLOCKS, STARTS = 450, 12, 3
COMMON = dict(Detail=100, ErrorPx=50, GroupLeast=4, GroupTreeLeast=500, LodCull=1)
PROFILES = {'0': dict(COMMON, GroupTrees=0, Mode=0), '6': dict(COMMON, GroupTrees=0, Mode=6), '7': dict(COMMON, GroupTrees=31, Mode=7)}
BACKEND = {0: 'stock', 6: 'lod', 7: 'indexed'}
FRAME = 'frame gpuFrame eligible replaced eligibleTris replacedTris early multiDraw cutGroups backendOK cpuCriticalUs cpuWorkUs gpuFrameUs gpuBusyUs intervalUs'.split()
WINDOW = 'scene baseline series block order slot run mode profileSha256 dllSha256 steady stalls lost pending wrongOwner errors backend trace'.split()
METRICS = FRAME[-5:]
RULES = dict(
    warm_frames=600, steady_frames=120, steady_windows=3, steady_spread=0.03, steady_timeout_s=90,
    stall_ms=250, tries_a_block=3,
    note='steady: after 600 frames in the first window of a start and 60 after any switch, three neighbouring rows of 120 frames whose medians of the '
         'GPU time and of the interval lie within 3 % of their own median. A window counts when its 450 frames follow each other, each has '
         'its scheduler path, its GPU intervals and its row, none is longer than 250 ms, and the port counted no failure.',
    quantiles='p50: the median; p99: the nearest rank upwards', bootstrap='starts, then blocks within a start; 10000, seed 251')


def sha(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def installed():
    return vr_bench.DLL if hasattr(vr_bench, 'DLL') else session.vr_bench.DLL


def schedule():
    """Every block of the plan with the start it belongs to: four blocks of each of a scene's four series a start."""
    rows = []
    for start in range(STARTS):
        for scene in ((0, 1), (1, 0), (0, 1))[start]:
            for j in range(BLOCKS // STARTS):
                four = [(f'S{scene + 1}-{base}', series) for base in '06' for series in ('AA', 'AB')]
                for pair, series in four[j % 4:] + four[:j % 4]:
                    rows.append(dict(start=start, scene=scene, pair=pair, series=series, block=start * (BLOCKS // STARTS) + j + 1))
    return rows


def plan(a):
    import run_acceptance as acceptance
    if (OUT / 'plan.json').exists():
        raise SystemExit(f'{OUT / "plan.json"} is there: a plan is made once (move the folder away for another series)')
    git = lambda *c: subprocess.run(['git', '-C', str(session.ROOT), *c], capture_output=True, text=True, check=True).stdout.strip()  # noqa: E731
    if git('status', '--porcelain', '--untracked-files=no'):
        raise SystemExit('the working tree has changes: commit them first')
    (OUT / 'profiles').mkdir(parents=True, exist_ok=True)
    for name, values in PROFILES.items():
        (OUT / f'profiles/mode{name}.json').write_text(json.dumps({'CyberpunkVR_VirtualGeometry' + k: v for k, v in values.items()}, indent=1) + '\n', encoding='utf-8')
    saves = {s: sha(session.SAVES / s / 'sav.dat') for s in SCENES}
    smi = subprocess.run(['nvidia-smi', '--query-gpu=name,driver_version,clocks.gr,clocks.mem,clocks.max.gr,clocks.max.mem,power.limit,temperature.gpu', '--format=csv,noheader'], capture_output=True, text=True).stdout.strip()
    ini = acceptance.VRPORT_INI.read_bytes()
    doc = dict(commit=git('rev-parse', 'HEAD'), dllSha256=sha(installed()), exeSha256=sha(acceptance.EXE_PATH), simSha256=sha(session.SIM_DLL),
               scenes=list(SCENES), frames=FRAMES, blocks=BLOCKS, multiplier=1, backend='indexed',
               profiles={n: sha(OUT / f'profiles/mode{n}.json') for n in PROFILES},
               written=time.strftime('%Y-%m-%dT%H:%M:%S%z'), saves=saves, gpu=smi, cpu=os.environ.get('PROCESSOR_IDENTIFIER'), vrport_ini=hashlib.sha256(ini).hexdigest(), eye=list(session.EYE),
               tools={n: sha(Path(__file__).parent / n) for n in ('final_series.py', 'session.py', 'src/critical_path.cpp')}, route='the save as it is loaded, the head at rest at (0, 1.7, 0) looking ahead',
               rules=RULES, schedule=schedule())
    (OUT / 'plan.json').write_text(json.dumps(doc, indent=1) + '\n', encoding='utf-8')
    (OUT / 'plan.sha256').write_text(sha(OUT / 'plan.json') + '\n', encoding='utf-8')
    print(json.dumps({k: v for k, v in doc.items() if k != 'schedule'}, indent=1), len(doc['schedule']), 'blocks')


def put(name, row):
    with open(OUT / name, 'a', encoding='utf-8') as f:
        f.write(json.dumps(row) + '\n')


class Invalid(Exception):
    pass


def card():
    """The graphics card as it is between two windows: clocks, heat, what holds the clocks back, memory."""
    what = 'clocks.gr,clocks.mem,temperature.gpu,power.draw,clocks_event_reasons.active,memory.used,pstate'
    said = subprocess.run(['nvidia-smi', '--query-gpu=' + what, '--format=csv,noheader,nounits'], capture_output=True, text=True).stdout.strip()
    return dict(zip(what.split(','), (x.strip() for x in said.split(','))))


class Fault(Invalid):
    """The port's own doing, not an instrument's."""


class Meter:
    """One running game."""
    ROW, ROWS = 16, 4096

    def __init__(self, run, folder):
        self.g, self.run, self.folder = session.game(), run, folder
        self.exe = next(p for p in (session.ROOT / f / 'Release/critical_path.exe' for f in ('build/vg-tools', 'build/vg-critical-path')) if p.exists())
        self.g.set32(session.full('VirtualGeometryFrameLog'), 1)
        self.g.set32(session.full('VirtualGeometryFlight'), 0)
        self.qpf = hitch_bench.qpc_frequency()
        self.first = True
        self.a_frame = {}  # submissions, by mode

    def use(self, mode):
        for name, value in PROFILES[str(mode)].items():
            self.g.set32(session.full('VirtualGeometry' + name), value)

    def count(self):
        return self.g.u64('CyberpunkVR_FrameProfileCount')

    def wait(self, count, timeout):
        end = time.monotonic() + timeout
        while self.count() < count:
            if time.monotonic() > end:
                raise Invalid('no frames')
            time.sleep(.05)

    def steady(self):
        begin = self.count()
        self.wait(begin + (RULES['warm_frames'] if self.first else 60), 120)
        self.first = False
        end, n, k = time.monotonic() + RULES['steady_timeout_s'], RULES['steady_frames'], RULES['steady_windows']
        begin = self.count()
        while time.monotonic() < end:
            self.wait(begin + n * k, 60)
            now = self.count()
            rows = hitch_bench.profile_records(self.g, now - n * k, now)
            spread = []
            for key in ('gpu', 'interval'):
                m = [statistics.median(r[key] for r in rows[i * n:i * n + n]) for i in range(k)]
                spread.append((max(m) - min(m)) / statistics.median(m))
            if max(spread) <= RULES['steady_spread']:
                return dict(spread=[round(s, 4) for s in spread])
            begin = now - n * (k - 1)  # one row on
        raise Invalid(f'not steady in {RULES["steady_timeout_s"]} s: {spread}')

    def counters(self):
        """What must not move while a window is measured: failures the port counts in mode 7 (a list that could not be made, a
        signal, no room, a generation the GPU found stale) and in mode 6's books; packets without exactly one owner."""
        g, n = self.g, len(session.WHYS)
        stat = [g.u64('CyberpunkVR_VirtualGeometryGroupStats', i) for i in (10, 11, 12, 17)]
        for _ in range(50):  # (a span may be half counted while this is read; packets nobody or two had stay so)
            why = struct.unpack(f'<{64 * n}Q', g.read(g.addr('CyberpunkVR_VirtualGeometryGroupWhy'), 64 * n * 8))
            unowned = sum(abs(why[i * n] - sum(why[i * n + 1:i * n + n])) for i in range(64))
            if not unowned:
                break
            time.sleep(.003)
        books = session.ledger(g)
        return dict(errors=stat + [books['unknown'], books['device']], owners=[books['resubmitted'], unowned])

    def window(self, mode, name):
        """What is measured, still raw; the traces are read when the block is over."""
        self.use(mode)
        steady = self.steady()
        steady['card'] = card()
        g, etl = self.g, self.folder / f'{name}.etl'
        before = self.counters()
        recorder = subprocess.Popen([self.exe, 'record', etl], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        try:
            if 'recording' not in recorder.stdout.readline():
                raise Invalid('no trace of the scheduler (an elevated shell?)')
            g.set32('CyberpunkVR_GpuTimelineRequest', int(self.a_frame.get(mode, 60) * (FRAMES + 25)))
            begin = self.count() + 8
            self.wait(begin + FRAMES + 3, 90)
            end = self.count()
            records = hitch_bench.profile_records(g, begin - 1, begin + FRAMES)
            rows = struct.unpack(f'<{self.ROW * self.ROWS}I', g.read(g.addr('CyberpunkVR_VirtualGeometryFrames'), self.ROW * self.ROWS * 4))
        finally:
            said, _ = recorder.communicate('\n')
        if recorder.returncode:
            raise Invalid(f'the trace of the scheduler is not whole: {said.strip()[-200:]}')
        deadline = time.monotonic() + 30
        while (state := g.u32('CyberpunkVR_GpuTimelineState')) not in (3, 4):
            if time.monotonic() > deadline:
                raise Invalid(f'the timeline of the queues is not over: state {state}')
            time.sleep(.1)
        if state != 3:
            raise Invalid('the timeline of the queues failed')
        n = g.u32('CyberpunkVR_GpuTimelineCount')
        timeline = [struct.unpack_from('<6Q', raw, 48 * i) for raw in (g.read(g.addr('CyberpunkVR_GpuTimelineRecords'), n * 48),) for i in range(n)]
        calibration = struct.unpack('<8Q', g.read(g.addr('CyberpunkVR_GpuTimelineCalib'), 64))
        after = self.counters()
        if g.u32(session.full('VirtualGeometryMode')) != mode:
            raise Invalid('the port left the mode')
        moved = {k: sum(abs(y - x) for x, y in zip(before[k], after[k])) for k in before}
        if any(moved.values()):
            raise Fault(f'the port counted failures: {before} {after}')
        marks = [r[2] for r in timeline if r[0] & 0xFF == 2]
        if len(marks) > 1:
            self.a_frame[mode] = max(20.0, 1.06 * sum(r[0] & 0xFF < 2 for r in timeline) / (len(marks) - 1))
        return dict(mode=mode, moved=moved, name=name, etl=etl, records=records, rows=rows, timeline=timeline, calibration=calibration, steady=steady, behind=end - begin - FRAMES)

    def frames(self, w):
        """The window's frames, whole or not at all."""
        tags, out = self.folder / 'tags.txt', self.folder / 'paths.tsv'
        tags.write_text(''.join(f'{r["present"]} {round(r["interval"] * 1000)} w\n' for r in w['records']))
        done = subprocess.run([self.exe, 'analyse', w['etl'], str(session.pid()), tags, out], capture_output=True, text=True)
        w['etl'].unlink()
        if done.returncode:
            raise Invalid(f'the paths: {done.stderr.strip()[-200:]}')
        paths = {}
        for line in out.read_text().splitlines()[1:]:
            v = line.split('\t')
            paths[int(v[1])] = float(v[3]), float(v[6]), float(v[7])
        return assemble(w, paths, self.qpf)


def assemble(w, paths, qpf, frames=FRAMES):
    """A window's frames out of what four instruments wrote of them, brought together by the clock of the presents. A frame
    one of them does not know, or knows twice, costs the window."""
    presents = [r['present'] for r in w['records']]
    close = qpf // 200  # 5 ms: the marks of one present are made within it

    def nearest(sorted_, at):
        i = bisect.bisect_left(sorted_, at)
        return min(sorted_[max(0, i - 1):i + 1], key=lambda x: abs(x - at), default=None)
    # the port's rows, by the clock of the present that ends them
    rows = {}
    for i in range(Meter.ROWS):
        r = w['rows'][i * Meter.ROW:(i + 1) * Meter.ROW]
        if r[8] | r[9]:
            rows[r[8] | r[9] << 32] = r
    clocks = sorted(rows)
    # what was given to the queues between two presents, on the processor's clock
    c = w['calibration']
    to_us = lambda kind, t: ((t - c[kind * 3 + 1]) / c[kind * 3] + c[kind * 3 + 2] / c[6]) * 1e6  # noqa: E731
    marks = sorted(r[2] for r in w['timeline'] if r[0] & 0xFF == 2)
    given = sorted((r[2], to_us(r[0] & 0xFF, r[4]), to_us(r[0] & 0xFF, r[5]), bool(r[4] and r[5])) for r in w['timeline'] if r[0] & 0xFF < 2)
    calls = [x[0] for x in given]
    stamps = [(r[1], r[4], r[5]) for r in w['timeline'] if r[0] & 0xFF < 2 and r[5] > r[4]]  # (what took no time may share its tick)
    if len(set(stamps)) != len(stamps):
        raise Invalid('a stamp of the graphics card was used twice')
    table, before, stalls = [], None, 0
    first = (rows[nearest(clocks, presents[0])][0], marks.index(nearest(marks, presents[0]))) if clocks and marks else None
    for a, b in zip(presents, presents[1:]):
        clock, (ma, mb) = nearest(clocks, b), (nearest(marks, a), nearest(marks, b))
        if clock is None or abs(clock - b) > close or None in (ma, mb) or max(abs(ma - a), abs(mb - b)) > close:
            raise Invalid(f'frame {len(table)}: no row or no mark of its present')
        r = rows[clock]
        if before is not None and r[0] != before + 1:
            raise Invalid(f'frame {len(table)}: row {r[0]} follows {before}')
        before = r[0]
        # (the frame by the queues' own count of the presents, from the window's first on)
        of_queues = first[0] + marks.index(mb) - first[1]
        if of_queues != r[0]:
            raise Invalid(f'frame {len(table)}: {of_queues} by the queues, {r[0]} by the port')
        if b not in paths or paths[b][1] > 0.05 * (b - a) / qpf * 1000:
            raise Invalid(f'frame {len(table)}: its path is not known')
        mine = given[bisect.bisect_right(calls, ma):bisect.bisect_right(calls, mb)]
        if not mine or not all(x[3] for x in mine):
            raise Invalid(f'frame {len(table)}: {len(mine)} submissions, some without their time')
        busy, end = 0.0, -1e18
        for _, x, y, _ in sorted(mine, key=lambda x: x[1]):
            busy += max(0.0, y - max(x, end))
            end = max(end, y)
        length = (b - a) / qpf * 1e6
        stalls += length > RULES['stall_ms'] * 1000
        if stalls:
            raise Invalid(f'frame {len(table)}: {length / 1000:.0f} ms, a stall')
        critical, _, work = paths[b]
        if w['mode'] == 0 and any(r[3:8]):
            raise Invalid(f'frame {len(table)}: a row of another mode, {r[3]} ranges replaced in mode 0')
        ok = int(r[3] != 0 or w['mode'] != 7)
        table.append([r[0], of_queues, r[1], r[3], r[2], r[4], r[5], r[6], r[7], ok, *(max(1, round(v)) for v in (critical * 1000, work * 1000, end - min(x[1] for x in mine), busy, length))])
    if len(table) != frames:
        raise Invalid(f'{len(table)} frames')
    w['counted'] = dict(stalls=stalls, lost=table[-1][0] - table[0][0] + 1 - len(table), pending=sum(not (r[4] and r[5]) for r in w['timeline'] if r[0] & 0xFF < 2 and marks[first[1]] < r[2] <= marks[first[1] + frames]))
    if w['mode'] == 7:
        t = [sum(x[k] for x in table) for k in range(2, 9)]
        gpu = [rows[nearest(clocks, p)] for p in (presents[0], presents[-1])]
        made = (gpu[1][10] - gpu[0][10]) % (1 << 32)
        w['gpu_commands_a_frame'] = round(made / frames, 1)
        if min(t[0], t[2], t[4], t[5], t[6]) == 0:
            raise Invalid(f'nothing of mode 7 was active: {t}')
    return table


def block(m, b, attempt):
    order = 'ABBA' if b['block'] % 2 else 'BAAB'
    base = int(b['pair'][-1])
    ident = f'{b["pair"]}-{b["series"]}-{b["block"]:02}-{attempt}'
    log = f'logs/{ident}.json'
    windows, said, fault = [], [], False
    try:
        for slot, side in enumerate(order, 1):
            mode = 7 if b['series'] == 'AB' and side == 'B' else base
            windows.append(m.window(mode, f'{ident}-{slot}'))
        for slot, w in enumerate(windows, 1):
            table = m.frames(w)
            trace = f'frames/{ident}-{slot}.csv'
            with open(OUT / trace, 'w', encoding='utf-8', newline='') as f:
                c = csv.writer(f, lineterminator='\n')
                c.writerow(FRAME)
                c.writerows(table)
            med = {k: statistics.median(x[FRAME.index(k)] for x in table) for k in METRICS}
            said.append(dict(slot=slot, mode=w['mode'], trace=trace, steady=w['steady'], wrongOwner=w['moved']['owners'], errors=w['moved']['errors'], **w['counted'], gpu_commands_a_frame=w.get('gpu_commands_a_frame'), **med))
        status, reason = 'VALID', ''
    except Invalid as e:
        status, reason, fault = 'INVALID', str(e), isinstance(e, Fault)
        for s in said:
            (OUT / s['trace']).unlink(missing_ok=True)
        for w in windows:
            w['etl'].unlink(missing_ok=True)
    alive = vr_bench.game_running()
    doc = dict(id=ident, pair=b['pair'], series=b['series'], block=b['block'], run=m.run, status=status, reason=reason, log=log, crash=not alive, vgFault=fault, order=order, at=time.strftime('%Y-%m-%dT%H:%M:%S'))
    (OUT / log).write_text(json.dumps(dict(doc, windows=said), indent=1) + '\n', encoding='utf-8')
    put('attempts.jsonl', doc)
    print(ident, status, reason, *(f'{s["mode"]}: {s["cpuCriticalUs"]:.0f}/{s["cpuWorkUs"]:.0f}/{s["gpuFrameUs"]:.0f}/{s["gpuBusyUs"]:.0f}/{s["intervalUs"]:.0f}' for s in said), flush=True)
    if not alive:
        raise SystemExit('the game is gone: the series ends here (attempts.jsonl has it)')
    if fault:
        raise SystemExit('a fault of the port: it is to be repaired, and the series made anew')
    return status == 'VALID'


def lines(name):
    p = OUT / name
    return [json.loads(x) for x in p.read_text(encoding='utf-8').splitlines()] if p.exists() else []


def check_plan():
    doc = json.loads((OUT / 'plan.json').read_text(encoding='utf-8'))
    if sha(OUT / 'plan.json') != (OUT / 'plan.sha256').read_text().strip():
        raise SystemExit('the plan was changed')
    import run_acceptance as acceptance
    for what, is_ in (('dllSha256', sha(installed())), ('exeSha256', sha(acceptance.EXE_PATH)), ('simSha256', sha(session.SIM_DLL)), *((('profiles', n), sha(OUT / f'profiles/mode{n}.json')) for n in PROFILES)):
        want = doc[what] if isinstance(what, str) else doc[what[0]][what[1]]
        if want != is_:
            raise SystemExit(f'{what}: the plan has {want}, there is {is_}')
    return doc


def start_of(start, scene, todo):
    """One launch of the scene, and in it these blocks."""
    session.launch(SCENES[scene])
    ident = f'{time.strftime("%Y%m%d-%H%M%S")}-{SCENES[scene]}-pid{session.pid()}'
    try:
        time.sleep(15)
        session.without_panel()
        put('runs.jsonl', dict(run=ident, scene=SCENES[scene], start=start, pid=session.pid(), dll=str(installed()), dllSha256=sha(installed()), at=time.strftime('%Y-%m-%dT%H:%M:%S')))
        with tempfile.TemporaryDirectory(prefix='vg-final-') as folder:
            m = Meter(ident, Path(folder))
            s = session.sim()
            s.head(yaw=0., pitch=0., roll=0., pos=(0., 1.7, 0.))
            for b in todo:
                before = sum((x['pair'], x['series'], x['block']) == (b['pair'], b['series'], b['block']) for x in lines('attempts.jsonl'))
                for attempt in range(before, before + RULES['tries_a_block']):
                    if block(m, b, attempt + 1):
                        break
                else:
                    raise SystemExit(f'{b}: {RULES["tries_a_block"]} attempts, none counts')
            m.use(0)
            m.g.set32(session.full('VirtualGeometryFrameLog'), 0)
    finally:
        session.close()


def pilot(a):
    global OUT
    OUT = OUT.with_name('final-pilot')
    for d in ('frames', 'logs'):
        (OUT / d).mkdir(parents=True, exist_ok=True)
    for scene in (0, 1):
        start_of(-1, scene, [dict(pair=f'S{scene + 1}-{base}', series='AB', block=j) for j in (1, 2, 3) for base in '06'])
    print('the instruments hold')


def run(a):
    doc = check_plan()
    for d in ('frames', 'logs'):
        (OUT / d).mkdir(exist_ok=True)
    for start in range(STARTS):
        for scene in (0, 1) if start % 2 == 0 else (1, 0):
            valid = {(x['pair'], x['series'], x['block']) for x in lines('attempts.jsonl') if x['status'] == 'VALID'}
            todo = [b for b in doc['schedule'] if (b['start'], b['scene']) == (start, scene) and (b['pair'], b['series'], b['block']) not in valid]
            if todo:
                start_of(start, scene, todo)
    print('every block of the plan has its windows')


def rank99(v):
    return sorted(v)[(99 * len(v) + 99) // 100 - 1]


def lows(intervals):
    """0.1 % lows: 1000 over the mean of the longest thousandth of all frames' intervals in ms, their number rounded up."""
    worst = sorted(intervals)[-((len(intervals) + 999) // 1000):]
    return 1e6 / statistics.mean(worst)


def bootstrap(blocks, starts, seed=251, n=10000):
    """The median of the blocks' differences: the starts drawn again, then whole blocks within each."""
    r, by = random.Random(seed), {}
    for d, s in zip(blocks, starts):
        by.setdefault(s, []).append(d)
    groups = list(by.values())
    m = sorted(statistics.median([x for g in r.choices(groups, k=len(groups)) for x in r.choices(g, k=len(g))]) for _ in range(n))
    return m[int(.025 * n)], m[int(.975 * n)]


def compute(folder):
    """windows.csv's rows, ci.json and summary.json out of the plan, the attempts, their logs and the frames themselves."""
    doc = json.loads((folder / 'plan.json').read_text(encoding='utf-8'))
    tried = [json.loads(x) for x in (folder / 'attempts.jsonl').read_text(encoding='utf-8').splitlines()]
    valid = {(x['pair'], x['series'], x['block']): x for x in tried if x['status'] == 'VALID'}
    windows, blocks, long = [], {}, {}
    for (pair, series, j), x in sorted(valid.items()):
        log = json.loads((folder / x['log']).read_text(encoding='utf-8'))
        meds = []
        for w in log['windows']:
            with open(folder / w['trace'], encoding='utf-8', newline='') as f:
                rows = [[int(v) for v in r] for r in list(csv.reader(f))[1:]]
            col = lambda k: [r[FRAME.index(k)] for r in rows]  # noqa: E731
            long.setdefault((pair, series, 'A' if x['order'][w['slot'] - 1] == 'A' else 'B'), []).extend(col('intervalUs'))
            q = {k: statistics.median(col(k)) for k in METRICS}
            q.update({k + 'P99': rank99(col(k)) for k in ('cpuCriticalUs', 'gpuFrameUs', 'intervalUs')})
            e, t = sum(col('eligible')), sum(col('eligibleTris'))
            q['share'], q['shareTris'] = sum(col('replaced')) / max(1, e), sum(col('replacedTris')) / max(1, t)
            meds.append(q)
            windows.append(dict(scene=pair[:2], baseline=pair[-1], series=series, block=j, order=x['order'], slot=w['slot'], run=x['run'], mode=w['mode'], profileSha256=doc['profiles'][str(w['mode'])],
                                dllSha256=doc['dllSha256'], steady=int(max(w['steady']['spread']) <= RULES['steady_spread']), **{k: w[k] for k in ('stalls', 'lost', 'pending', 'wrongOwner', 'errors')}, backend=BACKEND[w['mode']], trace=w['trace']))
        sign = [1 if c == 'A' else -1 for c in x['order']]
        blocks.setdefault((pair, series), []).append(dict(block=j, run=x['run'], sevens=[m for m, w in zip(meds, log['windows']) if w['mode'] == 7],
                                                          a=[m for m, c in zip(meds, x['order']) if c == 'A'], b=[m for m, c in zip(meds, x['order']) if c == 'B'],
                                                          d={k: sum(s * m[k] for s, m in zip(sign, meds)) / 2 for k in meds[0] if not k.startswith('share')}))
    ci, summary = {}, []
    for pair in PAIRS:
        aa, ab = blocks.get((pair, 'AA'), []), blocks.get((pair, 'AB'), [])
        if not aa or not ab:
            continue
        ci[pair] = {}
        for k in ab[0]['d']:
            noise = statistics.median(abs(b['d'][k]) for b in aa)
            d = [b['d'][k] for b in ab]
            gain = statistics.median(d)
            low, high = bootstrap(d, [b['run'] for b in ab])
            tail = k.endswith('P99')
            if tail:
                ok = gain >= -500 - noise
            elif k == 'intervalUs':
                ok = None
            else:
                ok = gain > 2 * noise and low > 0 and (k not in ('cpuCriticalUs', 'gpuFrameUs') or gain >= 300)
                ci[pair][k] = low
            summary.append(dict(pair=pair, metric=k, A=statistics.median(m[k] for b in ab for m in b['a']), B=statistics.median(m[k] for b in ab for m in b['b']), D=gain, noise=noise, low=low, high=high, passes=ok, blocks=len(ab),
                                without_a_start={r[:15]: statistics.median(x for x, b in zip(d, ab) if b['run'] != r) for r in dict.fromkeys(b['run'] for b in ab)} if len({b['run'] for b in ab}) > 1 else {}))
        for side in 'AB':
            v = long[pair, 'AB', side]
            summary.append(dict(pair=pair, metric='lows', side=side, frames=len(v), p95=sorted(v)[(95 * len(v) + 99) // 100 - 1], p999=sorted(v)[(999 * len(v) + 999) // 1000 - 1], low01_fps=round(lows(v), 2)))
        shares = [(m['share'], m['shareTris']) for b in ab for m in b['sevens']]
        summary.append(dict(pair=pair, metric='coverage', least=min(s[0] for s in shares), leastTris=min(s[1] for s in shares), windows=len(shares), passes=min(min(s) for s in shares) >= .5))
    return windows, ci, summary


def tables(a):
    check_plan()
    windows, ci, summary = compute(OUT)
    with open(OUT / 'windows.csv', 'w', encoding='utf-8', newline='') as f:
        c = csv.DictWriter(f, WINDOW, lineterminator='\n')
        c.writeheader()
        c.writerows(windows)
    (OUT / 'ci.json').write_text(json.dumps(ci, indent=1) + '\n', encoding='utf-8')
    (OUT / 'summary.json').write_text(json.dumps(summary, indent=1) + '\n', encoding='utf-8')
    print(f'{len(windows)} windows of {2 * len(PAIRS) * BLOCKS * 4}')
    for s in summary:
        if s['metric'] == 'lows':
            print(f"{s['pair']} {s['side']}: {s['frames']} frames, interval p95 {s['p95']} p99.9 {s['p999']} us, 0.1 % lows {s['low01_fps']} frames a second")
        elif s['metric'] == 'coverage':
            print(f"{s['pair']} coverage: at least {s['least']:.1%} of the ranges, {s['leastTris']:.1%} of the triangles, {s['windows']} windows: {'passes' if s['passes'] else 'FAILS'}")
        else:
            print(f"{s['pair']} {s['metric']:16} A {s['A']:9.0f} B {s['B']:9.0f} saves {s['D']:+8.0f} us, 95 % {s['low']:+.0f}..{s['high']:+.0f}, noise {s['noise']:.0f}: {'-' if s['passes'] is None else 'passes' if s['passes'] else 'FAILS'}")


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('step', choices=('pilot', 'plan', 'run', 'tables'))
    a = p.parse_args()
    dict(pilot=pilot, plan=plan, run=run, tables=tables)[a.step](a)
