"""ab.py -- virtual geometry off and on, A-B-B-A, in one process (vg.py bench SAVE).

    py -3.13 -B tools/virtual_geometry/vg.py bench AutoSave-4 [-- --keep] [-- --check]

One preset for every run (PRESET, docs/virtual-geometry-v3/TASK.md): the port's exports are set to it, the game's settings, the
eye's size and the port's file are held against build/vg-session/preset.json, which the first run writes, and a run that
differs does not begin. Between A and B one export changes: the switch. The save is loaded once, the world stands still
(`freeze 1`: time, weather, everybody), and every window is the same route from the same pose: rest, the head turned 60 degrees
to the left, a look, back, rest. 300 frames a window, the same pause behind every switch.

Of every frame: the processor's critical path without what it waited from outside (the graphics card; the game thread and the
driver's Reflex sleep go round while they wait: cvr-render game_thread_queues.rs writes that down) and the work of all the
game's threads, out of the scheduler's events (src/critical_path.cpp); the graphics card's frame by the port's timer (its first
list to its last), and how long any queue was busy (cvr-gpu queue_timeline.rs); the interval of the
presents. --check: no windows, one route with the counters of the walks and the pages and what each part of our lists takes
(CyberpunkVR_VirtualGeometryGroupClock), and, with an elevated shell, the functions on the critical path."""
import argparse
import bisect
import collections
import hashlib
import json
import os
import statistics
import struct
import subprocess
import sys
import threading
import time
from pathlib import Path

import session

sys.path[:0] = [str(session.ROOT / 'tools/vr_bench'), str(session.ROOT / 'tools/sim_harness')]
import devgame  # noqa: E402
import hitch_bench  # noqa: E402
import vr_bench  # noqa: E402

V = 'CyberpunkVR_VirtualGeometry'
PRESET = {'Detail': 100, 'ErrorPx': 50, 'GroupLeast': 4, 'GroupTreeLeast': 500, 'LodCull': 1, 'GroupTrees': 31, 'GroupTime': 0, 'GroupFault': 0,
          'FrameLog': 0, 'Flight': 0, 'LodCheck': 0, 'GroupProof': 0, 'Pictures': 0, 'ForceFallback': 0, 'GroupClosely': 2000,
          'PoolMegabytes': 32, 'PoolPages': 0, 'Giant': 0, 'GiantAim': 0, 'Early': 1, 'SourcePx': 100, 'SourceTriangles': 300000, 'TreesWorth': 150000, 'HiddenWorth': 150000}
# what else of the port's own is the same in every window, and what tells that the path was at work (counters since the start)
SAME = {'target width': (V + 'Target', 0), 'target height': (V + 'Target', 4), 'single pass': ('CyberpunkVR_SinglePass', 0),
        'engine single pass': ('CyberpunkVR_EngineSinglePass', 0), 'object velocity': ('CyberpunkVR_SceneObjectVelocity', 0)}
WORK = {'path frames': (V + 'LodStats', 0), 'first person once': ('CyberpunkVR_SceneVelocityOnce', 0), 'groups drawn': (V + 'GroupStats', 4),
        'draws drawn': (V + 'GroupStats', 5), 'submissions': (V + 'GroupStats', 31), 'backups': (V + 'GroupStats', 32),
        'chains and trees made': (V + 'Builds', 5), 'out of the file': (V + 'Builds', 6), 'made again': (V + 'Builds', 7), 'builder us': (V + 'Builds', 9),
        'packets put back': (V + 'EarlyStats', 4), 'leaders not recorded': (V + 'EarlyStats', 6), 'taken over: turned off': (V + 'EarlyStats', 15),
        'frames with trees': (V + 'Trees', 4), 'pages read': (V + 'Pages', 8), 'pages failed': (V + 'Pages', 10)}
BUILDS = 'asked jobs active ready taken made file again unstable cpu_us bytes failed'.split()
ON, OFF = 7, 0
FRAMES, PAUSE = 300, 4.0
KEEP = session.OUT / 'preset.json'
METRICS = 'critical work gpu busy interval'.split()
SETTINGS = Path(os.environ['LOCALAPPDATA']) / 'CD Projekt Red/Cyberpunk 2077/UserSettings.json'
sha = lambda p: hashlib.sha256(Path(p).read_bytes()).hexdigest()  # noqa: E731


class Invalid(Exception):
    pass


def yaw(t):
    """The route, in degrees to the left: 3 s of rest, 60 degrees in 1.2 s, a look of 2 s, back in 1.2 s, rest."""
    ease = lambda x: (x := min(max(x, 0.0), 1.0)) * x * (3 - 2 * x)  # noqa: E731
    return 60 * (ease((t - 3) / 1.2) - ease((t - 6.2) / 1.2))


class Route(threading.Thread):
    """The head on it, a hundred poses a second."""

    def __init__(self, s):
        super().__init__(daemon=True)
        self.s, self.over = s, False
        s.head()
        self.start()

    def run(self):
        start, last = time.perf_counter(), None
        while not self.over and (t := time.perf_counter() - start) < 12:
            if (now := yaw(t)) != last:
                self.s.head(yaw=now)
                last = now
            time.sleep(.01)
        self.s.head()


def settings(g):
    """What a frame's cost hangs on beside the switch, as it is now."""
    groups = {x['group_name']: {o['name']: o.get('value') for o in x['options']} for x in json.loads(SETTINGS.read_text(encoding='utf-8'))['data']}
    game = {k: v for k, v in groups.items() if k.startswith('/graphics') or k == '/video/display'}
    ini = dict(line.split('=', 1) for line in vr_bench.INI.read_text(encoding='utf-8', errors='replace').splitlines() if line.startswith('xr_') and '=' in line)
    ini.pop('xr_virtual_geometry', None)
    # `game` and `port` are files: what was asked for. `exports` is read from the process
    return dict(eye=list(session.eye_size()), target=list(target(g)), game=game, port=ini, exports={k: v for k, v in actual(g).items() if k not in ('GroupTime', 'Mode', *SAME)})


def number(g, name, offset=0):
    """None: this DLL has no such export."""
    try:
        return g.u32(name, offset)
    except (KeyError, RuntimeError):
        return None


def actual(g):
    """The switches as the process has them now."""
    return {**{k: number(g, V + k) for k in PRESET}, 'Mode': number(g, V + 'Mode'), **{k: number(g, *at) for k, at in SAME.items()}}


def work(g):
    out = {}
    for k, (name, i) in WORK.items():
        try:
            out[k] = g.u64(name, i)
        except (KeyError, RuntimeError):
            out[k] = None
    return out


def builds(g):
    """What the builder has to do now, and what it did since the start (lod/service.rs)."""
    return {k: g.u64(V + 'Builds', i) for i, k in enumerate(BUILDS)}


def target(g):
    """The size of the scene's depth target, both eyes: what the engine really renders at."""
    try:
        return g.u32(V + 'Target'), g.u32(V + 'Target', 4)
    except (KeyError, RuntimeError):
        return 0, 0


def use(g, mode):
    for k, v in PRESET.items():
        g.set32(V + k, v)
    g.set32(V + 'Mode', mode)


def same(g):
    now = settings(g)
    if now['port'].get('xr_framegen', '0').strip() != '0' or now['game']['/graphics/presets'].get('DynamicResolutionScaling') or now['eye'] != list(session.EYE):
        raise SystemExit(f'frame generation, a dynamic resolution or another eye: {now["port"].get("xr_framegen")}, {now["eye"]}')
    if not KEEP.exists():
        KEEP.write_text(json.dumps(now, indent=1), encoding='utf-8')
        print('the preset is fixed:', KEEP)
    was = json.loads(KEEP.read_text(encoding='utf-8'))
    # (a switch that was not written down before, and stands as the preset has it)
    new = {k: v for k, v in now['exports'].items() if k not in was['exports'] and v == PRESET[k]}
    if new:
        was['exports'].update(new)
        KEEP.write_text(json.dumps(was, indent=1), encoding='utf-8')
        print('added to the preset:', new)
    if was != json.loads(json.dumps(now)):
        for a in was:
            if was[a] != now[a]:
                print('differs:', a, *([k for k in was[a] if was[a][k] != now[a].get(k)] if isinstance(was[a], dict) else (was[a], now[a])))
        raise SystemExit('the settings are not those of the preset')
    return now


def exe():
    return next(p for p in (session.ROOT / f / 'Release/critical_path.exe' for f in ('build/vg-tools', 'build/vg-critical-path')) if p.exists())


class Meter:
    def __init__(self, g):
        self.g, self.s, self.a_frame, self.on = g, session.sim(), 70, None
        self.count = lambda: g.u64('CyberpunkVR_FrameProfileCount')
        self.rounds = lambda: g.u64('CyberpunkVR_GameThreadIdleCount')
        self.fixed = {k: v for k, v in ((k, number(g, *at)) for k, at in SAME.items()) if v is not None}

    def wait(self, count, timeout=60):
        end = time.monotonic() + timeout
        while self.count() < count:
            if time.monotonic() > end:
                raise Invalid('no frames')
            time.sleep(.01)

    def route(self):
        """Begins it; the count of the first frame that has it."""
        if self.on:
            self.on.over = True
            self.on.join()
        self.on = Route(self.s)
        return self.count() + 1

    def window(self, mode, folder, name, profile=False):
        g, etl = self.g, folder / f'{name}.etl'
        use(g, mode)
        self.s.head()
        time.sleep(PAUSE)
        before, did = self.stands(mode), work(g)
        recorder = subprocess.Popen([exe(), 'profile' if profile else 'record', etl], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        try:
            if 'recording' not in recorder.stdout.readline():
                raise Invalid('no trace of the scheduler (an elevated shell?)')
            g.set32('CyberpunkVR_GpuTimelineRequest', int(self.a_frame * (FRAMES + 60)))
            g.set32('CyberpunkVR_GameThreadIdleOn', 1)
            waits, first = [], self.rounds()
            begin = self.route()
            while self.count() < begin + FRAMES + 3:  # (the ring of the waits is read before it is written over)
                self.wait(min(begin + FRAMES + 3, self.count() + 30))
                first = self.waited(waits, first)
            records = hitch_bench.profile_records(g, begin - 1, begin + FRAMES)
        finally:
            g.set32('CyberpunkVR_GameThreadIdleOn', 0)
            said, _ = recorder.communicate('\n')
        if recorder.returncode:
            raise Invalid(f'the trace of the scheduler is not whole: {said.strip()[-200:]}')
        end = time.monotonic() + 60
        while (state := g.u32('CyberpunkVR_GpuTimelineState')) not in (3, 4):
            if time.monotonic() > end:
                raise Invalid(f'the timeline of the queues is not over: {state}')
            time.sleep(.1)
        if state != 3:
            raise Invalid('the timeline of the queues failed')
        n = g.u32('CyberpunkVR_GpuTimelineCount')
        raw = g.read(g.addr('CyberpunkVR_GpuTimelineRecords'), n * 48)
        timeline = [struct.unpack_from('<6Q', raw, 48 * i) for i in range(n)]
        clock = struct.unpack('<8Q', g.read(g.addr('CyberpunkVR_GpuTimelineCalib'), 64))
        after, now = self.stands(mode), work(g)
        did = {k: None if v is None or now[k] is None else now[k] - v for k, v in did.items()}
        if before != after:
            raise Invalid(f'the switches changed: {before} {after}')
        if mode != OFF and not did['path frames']:
            raise Invalid('the path was not at work')
        if mode == OFF and did['groups drawn']:
            raise Invalid('groups were drawn with the path off')
        marks = sum(r[0] & 0xFF == 2 for r in timeline)
        self.a_frame = max(30, 1.1 * sum(r[0] & 0xFF < 2 for r in timeline) / max(1, marks - 1))
        rounds = folder / f'{name}.rounds'
        rounds.write_text(''.join('%d %d %d %d\n' % (a, b, by, who >> 32) for a, b, by, who in waits))
        return dict(mode=mode, records=records, timeline=timeline, clock=clock, etl=etl, waits=waits, rounds=rounds, did=did, switches=after, gpu=self.own_times({r['present'] for r in records}))

    def stands(self, mode):
        """Every switch as it has to be, read from the process."""
        now = actual(self.g)
        want = {**PRESET, 'Mode': mode, **self.fixed}
        wrong = {k: (now[k], v) for k, v in want.items() if now[k] is not None and now[k] != v}
        if wrong:
            raise Invalid(f'not as it has to be (is, should be): {wrong}')
        return now

    def own_times(self, presents):
        """Every frame's own GPU time in us (cvr-gpu frame_timer.rs), by its Present: they come when the GPU is through with
        them, frames later. Whoever has none is missing."""
        ring, end, out = 4096, time.monotonic() + 3, {}
        while time.monotonic() < end and len(out) < len(presents):
            raw = struct.unpack(f'<{2 * ring}Q', self.g.read(self.g.addr('CyberpunkVR_GpuFrameRing'), 16 * ring))
            out = {p: (v & 0xFFFFFFFF, v >> 32) for p, v in zip(raw[::2], raw[1::2]) if p in presents}
            time.sleep(.1)
        if len({epoch for _, epoch in out.values()}) > 1:
            raise Invalid('the GPU timer was made anew meanwhile')
        return {p: us / 1000 for p, (us, _) in out.items()}

    def waited(self, to, first):
        """The game thread's waits that go round (cvr-render game_thread_queues.rs) from the `first` on go to `to`."""
        ring, count = 32768, self.rounds()
        if count - first > ring:
            raise Invalid(f'{count - first} waits at once')
        raw = self.g.read(self.g.addr('CyberpunkVR_GameThreadIdleRing'), 32 * ring)
        to += [struct.unpack_from('<4Q', raw, 32 * (i % ring)) for i in range(first, count)]
        return count

    def frames(self, w, folder):
        """Of every frame of the window METRICS, in ms (None: the GPU never told), and its Present. Nothing is left out but what
        one of the measures did not see at all; `w['lost']` says how many, and why."""
        tags, out = folder / 'tags.txt', folder / 'paths.tsv'
        tags.write_text(''.join(f'{r["present"]} {round(r["interval"] * 1000)} w\n' for r in w['records']))
        done = subprocess.run([exe(), 'analyse', w['etl'], str(session.pid()), tags, out, w['rounds']], capture_output=True, text=True)
        w['etl'].unlink()
        if done.returncode:
            raise Invalid(f'the paths: {done.stderr.strip()[-200:]}')
        paths = {int(v[1]): (float(v[3]), float(v[7])) for v in (line.split('\t') for line in out.read_text().splitlines()[1:])}
        qpf, c = hitch_bench.qpc_frequency(), w['clock']
        to_ms = lambda kind, t: ((t - c[kind * 3 + 1]) / c[kind * 3] + c[kind * 3 + 2] / c[6]) * 1e3  # noqa: E731
        given = sorted((r[2], to_ms(r[0] & 0xFF, r[4]), to_ms(r[0] & 0xFF, r[5])) for r in w['timeline'] if r[0] & 0xFF < 2 and r[4] and r[5])
        calls, table, lost = [x[0] for x in given], [], collections.Counter()
        presents = [r['present'] for r in w['records']]
        for a, b in zip(presents, presents[1:]):
            mine = given[bisect.bisect_right(calls, a):bisect.bisect_right(calls, b)]
            if b not in paths or not mine:
                lost['no path of the processor' if b not in paths else 'nothing on the queues'] += 1
                continue
            if b not in w['gpu']:
                lost['no GPU time of its own (kept)'] += 1
            busy, end = 0.0, -1e18
            for _, x, y in sorted(mine, key=lambda x: x[1]):
                busy, end = busy + max(0.0, y - max(x, end)), max(end, y)
            table.append((*paths[b], w['gpu'].get(b), busy, (b - a) / qpf * 1e3, b))
        w['lost'] = dict(lost)
        if len(table) < 0.97 * FRAMES or sum(t[2] is not None for t in table) < 0.97 * FRAMES:
            raise Invalid(f'{len(table)} whole frames of {FRAMES}: {w["lost"]}')
        return table


def quantiles(table):
    out = {}
    for i, k in enumerate(METRICS):
        v = sorted(t[i] for t in table if t[i] is not None)
        out[k] = statistics.median(v)
        out[k + '99'] = v[min(len(v) - 1, -(-99 * len(v) // 100) - 1)]
    return out


def begin(save):
    if not vr_bench.game_running():
        session.launch(save)
    g = session.game()
    use(g, OFF)
    time.sleep(12)
    devgame.cmd('god')
    use(g, ON)
    m = Meter(g)
    for name in ('Count', 'Ring', 'On'):
        g.addr('CyberpunkVR_GameThreadIdle' + name)
    # the world stands still first: what the route shows is the same every time, and so is what has to be made for it. Then the
    # route once, and again while it asks for anything that is not there
    devgame.cmd('freeze 1', wait='freeze:')
    begun, was = time.monotonic(), builds(g)
    for i in range(12):
        at = builds(g)
        m.route()
        time.sleep(12)
        end = time.monotonic() + 240
        while any((now := builds(g))[k] for k in ('asked', 'jobs', 'active', 'ready')) and time.monotonic() < end:
            time.sleep(.5)
        new = now['made'] + now['file'] - at['made'] - at['file']
        print(f"  route {i + 1}: {now['made'] - at['made']} made, {now['file'] - at['file']} out of the file, {now['again'] - at['again']} made again, {now['unstable'] - at['unstable']} unstable", flush=True)
        if any(now[k] for k in ('asked', 'jobs', 'active', 'ready')):
            raise SystemExit(f'the builder is not through after 240 s: {now}')
        if i and not new:
            break
    else:
        print('NOT WARM: every route still asks for something')
    print(f"warm after {time.monotonic() - begun:.0f} s: {now['made'] - was['made']} made, {now['file'] - was['file']} out of the file, {(now['cpu_us'] - was['cpu_us']) / 1e6:.1f} s of the builder's processor time")
    time.sleep(2)
    return g, m


def bench(a, folder):
    g, m = begin(a.save)
    now = same(g)
    dll = sha(vr_bench.DLL)
    print(f'{a.save}: DLL {dll[:20]}, eye {now["eye"]}, target {now["target"]}', flush=True)
    windows, told, lines = [], [], ['window\tmode\tpresent\t' + '\t'.join(METRICS)]
    for i, mode in enumerate((OFF, ON, ON, OFF)):
        for attempt in range(3):
            try:
                w = m.window(mode, folder, f'w{i}')
                table = m.frames(w, folder)
                windows.append((mode, quantiles(table)))
                told.append(dict(window=i + 1, mode=mode, attempt=attempt + 1, frames=len(table), lost=w['lost'], work=w['did'], switches=w['switches']))
                lines += [f'{i + 1}\t{mode}\t{t[5]}\t' + '\t'.join('' if x is None else f'{x:.3f}' for x in t[:5]) for t in table]
                break
            except Invalid as e:
                print(f'window {i + 1} again: {e}', flush=True)
        else:
            raise SystemExit('a window could not be measured')
    rows = []
    print(f'{"":22}' + ''.join(f'{"AB"[mode == ON]:>9}' for mode, _ in windows) + f'{"B - A":>10}{"|A - A|":>10}')
    for k in (x + y for x in METRICS for y in ('', '99')):
        v = [q[k] for _, q in windows]
        d, noise = (v[1] + v[2] - v[0] - v[3]) / 2, abs(v[0] - v[3])
        rows.append(dict(metric=k, windows=[round(x, 3) for x in v], difference=round(d, 3), noise=round(noise, 3)))
        print(f'{k.replace("99", " p99"):22}' + ''.join(f'{x:9.2f}' for x in v) + f'{d:+10.2f}{noise:10.2f}')
    out = session.OUT / f'ab-{a.save}.json'
    out.write_text(json.dumps(dict(save=a.save, dll=dll, at=time.strftime('%F %T'), settings=now, rows=rows, windows=told), indent=1), encoding='utf-8')
    out.with_name(f'ab-{a.save}-frames.tsv').write_text('\n'.join(lines) + '\n', encoding='utf-8')  # every frame, nothing left out
    print(out)


def counters(g):
    arrays = dict(once=12, clock=8, hidden=5, memory=16, cuts=16, stats=40, depth=10, pages=20, early=17, reuse=512, lists=2, finer=24, trees=6, asked=7, instances=4, records=5)
    names = dict(asked='Asked', records='Records', instances='Instances', trees='Trees', finer='Finer', early='EarlyStats', reuse='Reuse', lists='Lists', once='GroupOnce', clock='GroupClock', hidden='Hidden', memory='Memory', cuts='GroupCuts', stats='GroupStats', depth='GroupDepth', pages='Pages')
    out = dict(frame=g.u64('CyberpunkVR_PresentTiming', 0))
    for k, n in arrays.items():
        try:
            out[k] = [g.u64(V + names[k], i) for i in range(n)]
        except (KeyError, RuntimeError):
            pass
    return out


def check(a, folder):
    g, m = begin(a.save)
    print(json.dumps({k: v for k, v in same(g).items() if k in ('eye', 'target', 'exports')}))
    use(g, ON)
    g.set32(V + 'GroupTime', 1)
    m.s.head()
    time.sleep(3)
    for what in ('at rest', 'the route'):
        x = counters(g)
        if what == 'the route':
            m.route()
            time.sleep(12)
        else:
            time.sleep(4)
        y = counters(g)
        frames = y['frame'] - x['frame']
        d = {k: [round((q - p) / frames, 2) for p, q in zip(x[k], y[k])] for k in x if k != 'frame'}
        c, ticks = [q - p for p, q in zip(x['clock'], y['clock'])], y['clock'][7]
        print(f'-- {what}: {frames} frames')
        print('  decided, walks, again, no room, books, OTHER WAY, -, -, direct, late draws, late walks, a frame\'s own:', d['once'], 'other way in all', y['once'][5] - x['once'][5])
        print('  our lists, ms a frame: scene %.4f, depth levels %.4f, walks %.4f, copies %.4f, large meshes %.4f, commands %.4f' % tuple(v / ticks * 1e3 / frames for v in c[:6]), 'lists a frame', round(c[6] / frames, 2))
        wide = lambda n, i: ((y[n][i] | y[n][i + 1] << 32) - (x[n][i] | x[n][i + 1] << 32)) / frames  # noqa: E731
        print('  walks', dict(zip('walks nodes nodes_out clusters out turned hidden coarser one_eye lost'.split(), d['cuts'])), 'triangles', round(wide('cuts', 10)), '->', round(wide('cuts', 12)))
        print('  commands', d['stats'][16], 'stale', d['stats'][17], 'triangles', round(wide('stats', 20)), 'out of view', d['stats'][23], 'now', y['stats'][24:31], 'reserve', d['stats'][32:34], 'failed', d['stats'][10:13])
        print('  depth', d['depth'])
        w = [q - p for p, q in zip(x['trees'], y['trees'])]
        print(f"  trees: in {w[4]} frames, not in {w[5]}; {y['trees'][1]} of {y['trees'][0]} trials since the start were worth it, {y['trees'][2]} triangles a frame spared in the last")
        q, i = [(b - a) % 2 ** 32 / frames for a, b in zip(x['asked'], y['asked'])], [b - a for a, b in zip(x['instances'], y['instances'])]
        print('  whole draws a frame: asked about %.1f, seen by neither eye %.1f of %.0f triangles, %.1f of them out of both views' % tuple(q[:4]))
        print('  parts of the world a frame: %.1f, seen by neither eye %.1f, and %.1f draws went with them' % tuple(q[4:]))
        r = [b - a for a, b in zip(x['records'], y['records'])]
        print(f"  records: {r[0]} made, {r[1]} met again, {r[2]} made anew for a change; {y['records'][3]} parts now, begun anew {r[4]} times")
        print(f"  instances: {i[0]} rows changed by the engine, {i[1]} written ({i[2]} bytes); {y['instances'][3]} wait now")
        h, now = [q - p for p, q in zip(x['hidden'], y['hidden'])], y['hidden'][4]
        print(f'  what is hidden: asked for {h[0]} times, not for {h[1]}, for it hid too little; {h[3]} of {h[2]} trials were worth it, {now} triangles a frame in the last')
        mb = [v / 2 ** 20 for v in y['memory']]
        print('  MB now: pages %.1f, output %.1f, tables %.1f, lists of mode 6 %.1f, large meshes %.1f; of the card %.1f (%.1f at most)' % (*mb[:5], mb[7], mb[8]),
              '; upload %.1f, readback %.1f (%.1f at most)' % (mb[5], mb[6], mb[10]), f"; refused {y['memory'][11]} times")
        if 'pages' in d:
            print('  pages', dict(zip('pool there most stored stored_bytes trees engine_bytes wanted read read_bytes failed published again evicted kept waiting missed drawn drawn_bytes refused'.split(), y['pages'])))
    print(json.dumps(session.groups(g, 2)))
    recording(g)
    g.set32(V + 'GroupTime', 0)
    if a.where:
        for mode, name in ((OFF, 'off'), (ON, 'on')):
            w = m.window(mode, folder, name, profile=True)
            tags = folder / 'tags.txt'
            tags.write_text(''.join(f'{r["present"]} {round(r["interval"] * 1000)} {name}\n' for r in w['records']))
            subprocess.run([exe(), 'where', w['etl'], str(session.pid()), tags, session.OUT / f'where-{name}.tsv', w['rounds']], check=True)
            w['etl'].unlink()
        where()


def recording(g, seconds=3):
    """While GroupTime is on: what recording asks for and how much of it is answered from before; what is taken over from the
    engine before its packets are made, and what either costs. The processor's cycles by its own clock (QPC), not by a number."""
    qpf = hitch_bench.qpc_frequency()
    a, t = counters(g), time.perf_counter()
    c0, q0 = g.u64(V + 'Clock', 0), g.u64(V + 'Clock', 1)
    time.sleep(seconds)
    b = counters(g)
    c1, q1 = g.u64(V + 'Clock', 0), g.u64(V + 'Clock', 1)
    frames = b['frame'] - a['frame']
    if frames <= 0 or q1 <= q0:
        print('recording: no frames, nothing to say')
        return
    a_us = (c1 - c0) / ((q1 - q0) / qpf) / 1e6
    d = {k: [y - x for x, y in zip(a[k], b[k])] for k in ('early', 'reuse', 'lists', 'finer') if k in a}
    print(f'  a microsecond is {a_us:.1f} cycles; {frames} frames')
    names = 'chunks asked|new in the frame|as in the last one|trees asked|decided|skeletons asked|decided'.split('|')
    for stage in (3, 5, 6):
        row = d['reuse'][stage * 8:stage * 8 + 7]
        print(f'  stage {stage}, a frame: ' + ', '.join(f'{n} {v / frames:.0f}' for n, v in zip(names, row)))
    print('  lists of packets a frame: %.0f, looked at %.0f' % tuple(v / frames for v in d['lists']))
    e = d['early']
    each = lambda cycles, n: cycles / a_us * 1000 / n if n else 0  # noqa: E731
    print(f"  taken over a frame: {e[0] / frames:.0f} calls for the view, {e[1] / frames:.0f} led, {e[2] / frames:.0f} held, {e[3] / frames:.0f} packets not made, {e[4] / frames:.0f} put back behind {e[5] / frames:.0f} leaders")
    print(f'    the engine takes {each(e[10], e[11]):.0f} ns a call, holding {each(e[12], e[2]):.0f} ns, putting back {each(e[13], e[4]):.0f} ns a packet: '
          f"{(e[2] * each(e[10], e[11]) - e[12] / a_us * 1000 - e[13] / a_us * 1000) / frames / 1000:.0f} us a frame less, over all threads (sorting not counted)")
    print(f'    not recorded {e[6]}, no room {e[7]}, compared {e[8]}, different {e[9]} (changed by the engine within a frame {e[16]}), turned off {e[15]}')
    f = d['finer']
    print('  engine levels a frame: %.0f coarser ones, %.0f off by more than is allowed, a finer one given for %.0f; not for want of: knowledge %.0f, trees %.0f, still materials %.0f, few whole triangles %.0f, room %.0f, instances %.0f' % tuple(v / frames for v in (*f[:8], f[18])))
    m = b['finer']
    print(f'    {m[8]} meshes measured, {m[9]} with no level that differs; the last one given: mesh {m[10]:X}, level {m[11] >> 8} for {m[11] & 255}, which is off by {m[12] / 1e3:.2f} mm of {m[13] / 1e3:.2f} mm allowed')
    print(f'    {f[14] / frames:.0f} triangles a frame more than the engine\'s, the finest level for {f[17] / frames:.0f}; {m[15] / 1e3:.2f} times the pixels asked for are allowed now, more than once in {f[16]} of {frames} frames')
    if e[9]:
        raise SystemExit('a packet that was held is not what the engine would have made: [vg-early] in the log')


# the engine's functions that make, sort and record a view's packets (docs/virtual-geometry-producer-20261225.md)
PREPARATION = {'gather: a proxy': '344B7D0 344BD50 344D500 354C730 344BA30 344BBB0 3468180', "gather: a chunk's packets": '344ABE0 344B170 344C270 351FC60 351FE40 351B9D0 3523400 3526DB0 3541350 349D9B0 349D800',
               'prepare: copy, filter': '33F74F0 34EEF50 34EE6D0 34EE570 34EECC0', 'prepare: sort': '34EE830 34EFDE0 34F0050 34F0270 34F07B0 34F0DE0 34F0FD0 34F1BB0', 'numbers given up': '3506B20 33E0D90 33E0C70 33E0B50',
               'record': '33F76D0 34EF0C0 34EBBF0 34EC880 34ECCF0 34ED6E0 34EE4E0 3546100 3921A70'}


def functions(b):
    """The functions' beginnings a 64-bit module has unwind data for, sorted; the parts of one count as one."""
    word = lambda at: struct.unpack_from('<I', b, at)[0]  # noqa: E731
    pe = word(0x3C)
    n, optional = struct.unpack_from('<H', b, pe + 6)[0], struct.unpack_from('<H', b, pe + 20)[0]
    sections = [struct.unpack_from('<4I', b, pe + 24 + optional + 40 * i + 8) for i in range(n)]
    file = lambda rva: next(raw + rva - at for size, at, there, raw in sections if at <= rva < at + max(size, there))  # noqa: E731
    at, size = word(pe + 24 + 112 + 24), word(pe + 24 + 112 + 28)
    starts = []
    for i in range(size // 12):
        begin, _, info = struct.unpack_from('<3I', b, file(at) + 12 * i)
        if not b[file(info & ~3)] >> 3 & 4:  # (a part of another function's: it goes with what is before it)
            starts.append(begin)
    return sorted(starts)


def where(top=45):
    """The functions the critical path ran in, off and on, in microseconds a frame."""
    modules = [line.split('|') for line in subprocess.run(['powershell', '-NoProfile', '-Command', f'(Get-Process -Id {session.pid()}).Modules | ForEach-Object {{ "$([long]$_.BaseAddress)|$($_.ModuleMemorySize)|$($_.FileName)" }}'], capture_output=True, text=True).stdout.split('\n') if '|' in line]
    modules = sorted((int(b), int(n), p.strip()) for b, n, p in modules)
    starts, tables = [m_[0] for m_ in modules], {}

    def name(ip):
        i = bisect.bisect_right(starts, ip) - 1
        if i < 0 or ip >= modules[i][0] + modules[i][1]:
            return 'kernel' if ip >> 47 else '?'
        base, _, path = modules[i]
        if not path.lower().endswith(('cyberpunk2077.exe', 'cyberpunkvrport.dll')):
            return Path(path).name
        if path not in tables:
            tables[path] = functions(Path(path).read_bytes())
        t = tables[path]
        return f'{Path(path).stem[:12]}+{t[max(0, bisect.bisect_right(t, ip - base) - 1)]:X}'
    sums = {}
    for way in ('off', 'on'):
        path, all_, frames = collections.Counter(), collections.Counter(), 1
        for line in (session.OUT / f'where-{way}.tsv').read_text().splitlines():
            _, at, p, n = line.split('\t')
            if at == 'frames':
                frames = int(p)
                continue
            f = name(int(at, 16))
            path[f] += int(p)
            all_[f] += int(n)
        sums[way] = {f: (path[f] * 122.1 / frames, all_[f] * 122.1 / frames) for f in all_}
    print(f'{"us a frame":34}{"path off":>10}{"path on":>10}{"all off":>10}{"all on":>10}')
    get = lambda way, f: sums[way].get(f, (0, 0))  # noqa: E731
    for f in sorted(set(sums['off']) | set(sums['on']), key=lambda f: -max(get('off', f)[0], get('on', f)[0]))[:top]:
        print(f'{f:34}' + ''.join(f'{get(w, f)[i]:10.1f}' for i in (0, 1) for w in ('off', 'on')))
    for what, rvas in PREPARATION.items():
        of = [f'Cyberpunk207+{int(r, 16):X}' for r in rvas.split()]
        print(f'{what:34}' + ''.join(f'{sum(get(w, f)[i] for f in of):10.1f}' for i in (0, 1) for w in ('off', 'on')))
    for i, what in enumerate(('path', 'all')):
        print(what, {w: round(sum(v[i] for v in sums[w].values()) / 1000, 2) for w in sums})


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('save', nargs='?', default='AutoSave-4')
    p.add_argument('--keep', action='store_true', help='the game stays open')
    p.add_argument('--check', action='store_true')
    p.add_argument('--where', action='store_true', help='with --check: the functions on the critical path')
    a = p.parse_args()
    folder = session.OUT / 'ab'
    folder.mkdir(parents=True, exist_ok=True)
    try:
        (check if a.check else bench)(a, folder)
    finally:
        try:
            use(session.game(), OFF)
            devgame.cmd('freeze 0', wait='freeze:')
        except Exception as e:  # noqa: BLE001 (the game may be gone)
            print('the game was left as it is:', e)
        for f in folder.iterdir():
            f.unlink()
        folder.rmdir()
        if not a.keep:
            session.close()


if __name__ == '__main__':
    main()
