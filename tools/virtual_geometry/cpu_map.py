"""cpu_map.py -- which of the engine's own jobs the processor's time goes to, over all threads and on the critical path, in the
running game started with the jobs' names on (cpu_map.py launch SAVE does that; an elevated shell).

    py -3.13 -B tools/virtual_geometry/cpu_map.py launch [AutoSave-4]
    py -3.13 -B tools/virtual_geometry/cpu_map.py take --out FOLDER [--rounds 6] [--mode 0] [--move]
    py -3.13 -B tools/virtual_geometry/cpu_map.py systems FOLDER...
    py -3.13 -B tools/virtual_geometry/cpu_map.py show FOLDER [--top 60] [--by job|function|thread] [--job NAME]

Every core says 8192 times a second where it is (src/critical_path.cpp `profile`), and the port's timeline says which job or
render node ran on that thread then (CVR_JOB_TIMELINE, view_chain_timeline.rs): the innermost one that began before the
sample and ended after it. A round is about 2 s, what the timeline's ring holds. The names are the engine's own."""
import argparse
import bisect
import collections
import json
import os
import re
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import ab
import session

sys.path[:0] = [str(session.ROOT / 'tools/vr_bench')]
import hitch_bench  # noqa: E402
import vr_bench  # noqa: E402

TICK = 1000 / 8192  # ms of one core a sample stands for


def take(a):
    g, s = session.game(), session.sim()
    a.out.mkdir(parents=True, exist_ok=True)
    ab.use(g, a.mode)
    s.head()
    time.sleep(6)
    count, rounds = lambda: g.u64('CyberpunkVR_FrameProfileCount'), lambda: g.u64('CyberpunkVR_GameThreadIdleCount')
    meter = ab.Meter(g)
    modules = subprocess.run(['powershell', '-NoProfile', '-Command', f'(Get-Process -Id {session.pid()}).Modules | ForEach-Object {{ "$([long]$_.BaseAddress)|$($_.ModuleMemorySize)|$($_.FileName)" }}'], capture_output=True, text=True).stdout
    (a.out / 'modules.txt').write_text(modules, encoding='utf-8')
    with tempfile.TemporaryDirectory(prefix='vg-map-') as folder:
        folder = Path(folder)
        for n in range(a.rounds):
            etl, waits, first = folder / 'round.etl', [], rounds()
            recorder = subprocess.Popen([ab.exe(), 'profile', etl], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
            if 'recording' not in recorder.stdout.readline():
                raise SystemExit('no trace: is this an elevated shell?')
            g.set32('CyberpunkVR_GameThreadIdleOn', 1)
            if a.move:
                meter.route()
            cursor, begin = vr_bench.node_timeline_start(g), count()
            time.sleep(a.seconds)
            end = count()
            spans = vr_bench.node_timeline_collect(g, cursor, a.out / f'spans-{n}.json')
            first = meter.waited(waits, first)
            g.set32('CyberpunkVR_GameThreadIdleOn', 0)
            said, _ = recorder.communicate('\n')
            if recorder.returncode:
                raise SystemExit(f'round {n}: the trace is not whole: {said}')
            records = hitch_bench.profile_records(g, begin, end)
            (folder / 'tags.txt').write_text(''.join(f'{r["present"]} {round(r["interval"] * 1000)} w\n' for r in records))
            (folder / 'waits.txt').write_text(''.join('%d %d %d %d\n' % (x, y, by, who >> 32) for x, y, by, who in waits))
            subprocess.run([ab.exe(), 'where', etl, str(session.pid()), folder / 'tags.txt', folder / 'where.tsv', folder / 'waits.txt'], check=True, capture_output=True,
                           env={**os.environ, 'CRITICAL_PATH_SAMPLES': str(a.out / f'samples-{n}.txt')})
            etl.unlink()
            print(f'round {n}: {len(records)} frames, {spans["kept"]} spans, {spans["lost"]} lost', flush=True)


def exports(b):
    """A 64-bit module's exports: where, name; sorted."""
    word = lambda at: struct.unpack_from('<I', b, at)[0]  # noqa: E731
    pe = word(0x3C)
    n, optional = struct.unpack_from('<H', b, pe + 6)[0], struct.unpack_from('<H', b, pe + 20)[0]
    sections = [struct.unpack_from('<4I', b, pe + 24 + optional + 40 * i + 8) for i in range(n)]
    file = lambda rva: next(raw + rva - at for size, at, there, raw in sections if at <= rva < at + max(size, there))  # noqa: E731
    if not word(pe + 24 + 112):
        return []
    d = file(word(pe + 24 + 112))
    count, functions, names, ordinals = word(d + 24), file(word(d + 28)), file(word(d + 32)), file(word(d + 36))
    out = []
    for i in range(count):
        at = file(word(names + 4 * i))
        out.append((word(functions + 4 * struct.unpack_from('<H', b, ordinals + 2 * i)[0]), b[at:b.index(0, at)].decode('latin-1')))
    return sorted(out)


class Symbols:
    """The port's functions by their names (its PDB beside the installed DLL)."""
    def __init__(self, path):
        import ctypes as c
        self.c, self.h = c, c.WinDLL('dbghelp')
        self.h.SymInitializeW.argtypes = c.c_void_p, c.c_wchar_p, c.c_int
        self.h.SymLoadModuleExW.argtypes = c.c_void_p, c.c_void_p, c.c_wchar_p, c.c_wchar_p, c.c_uint64, c.c_uint32, c.c_void_p, c.c_uint32
        self.h.SymLoadModuleExW.restype = c.c_uint64
        self.h.SymFromAddr.argtypes = c.c_void_p, c.c_uint64, c.POINTER(c.c_uint64), c.c_void_p
        self.h.SymSetOptions(0x2 | 0x10)
        self.me, self.base = 0x5157, 0x180000000
        self.h.SymInitializeW(self.me, str(Path(path).parent), 0)
        self.good = self.h.SymLoadModuleExW(self.me, None, path, None, self.base, 0, None, 0) != 0

    def __call__(self, rva):
        c, b = self.c, self.c.create_string_buffer(88 + 1024)
        struct.pack_into('<I', b, 0, 88)
        struct.pack_into('<I', b, 80, 1000)
        if not self.good or not self.h.SymFromAddr(self.me, self.base + rva, None, b):
            return f'{rva:X}'
        name = b.raw[84:].split(bytes(1))[0].decode('utf-8', 'replace')
        return re.sub(r'::h[0-9a-f]{16}$', '', name)


class Names:
    def __init__(self, folder):
        self.modules = sorted((int(b), int(n), p.strip()) for b, n, p in (x.split('|') for x in (folder / 'modules.txt').read_text(encoding='utf-8').split('\n') if x.count('|') == 2))
        self.starts, self.tables, self.known = [m[0] for m in self.modules], {}, {}

    def __call__(self, ip):
        if ip in self.known:
            return self.known[ip]
        i = bisect.bisect_right(self.starts, ip) - 1
        if i < 0 or ip >= self.modules[i][0] + self.modules[i][1]:
            r = 'kernel' if ip >> 47 else '?'
        else:
            base, _, path = self.modules[i]
            stem = Path(path).stem.lower()
            if stem in ('cyberpunk2077', 'cyberpunkvrport'):
                if path not in self.tables:
                    self.tables[path] = ab.functions(Path(path).read_bytes())
                t = self.tables[path]
                at = t[max(0, bisect.bisect_right(t, ip - base) - 1)]
                if stem != 'cyberpunk2077' and 'port' not in self.tables:
                    self.tables['port'] = Symbols(path)
                r = f'{at:X}' if stem == 'cyberpunk2077' else 'port!' + self.tables['port'](ip - base)
            elif stem in ('ntdll', 'kernelbase', 'kernel32', 'user32', 'win32u'):
                if path not in self.tables:
                    self.tables[path] = exports(Path(path).read_bytes())
                t = self.tables[path]
                r = stem + '!' + t[max(0, bisect.bisect_right(t, (ip - base, chr(0x10FFFF))) - 1)][1]
            else:
                r = Path(path).name.lower()
        self.known[ip] = r
        return r


def load(folder):
    """Every sample: job, thread's name, function, on the path; and how many frames."""
    name, out, frames = Names(folder), collections.Counter(), 0
    for f in sorted(folder.glob('samples-*.txt')):
        v = json.loads((folder / f.name.replace('samples', 'spans')).with_suffix('.json').read_text(encoding='utf-8'))
        names, by = v['names'], collections.defaultdict(list)
        lo, hi = min(s[0] for s in v['spans']), max(s[1] for s in v['spans'])
        for a, b, rva, kind, tid, extra in v['spans']:
            if kind in (0, 1, 2):
                by[tid].append((a, b, f'node {rva:X}'))
            elif kind in (20, 21):
                by[tid].append((a, b, names.get(str(extra)) or f'job {rva:X}'))
            elif kind in (14, 15, 10, 9, 8, 12):
                by[tid].append((a, b, {14: '(world tick itself)', 15: '(game thread waits)', 10: '(game frame itself)', 9: '(view job itself)', 8: '(view flush itself)', 12: '(sub-scene itself)'}[kind]))
        threads, rows, seen = {}, [], set()
        with f.open() as lines:
            for line in lines:
                if line[0] == '#':
                    tid, _, who = line[1:].strip().partition(' ')
                    threads[int(tid)] = who
                    continue
                present, tid, at, ip, on = line.split()
                at = int(at)
                if lo <= at <= hi:
                    seen.add(present)
                    rows.append((int(tid), at, int(ip, 16), on == '1'))
        frames += len(seen)
        rows.sort()
        # (jobs nest: a stack of what is open on the thread)
        last, open_, spans, k = None, [], [], 0
        for tid, at, ip, on in rows:
            if tid != last:
                last, open_, spans, k = tid, [], sorted(by.get(tid, []), key=lambda s: (s[0], -s[1])), 0
            while k < len(spans) and spans[k][0] <= at:
                open_.append(spans[k])
                k += 1
            open_ = [s for s in open_ if s[1] > at]
            job = min(open_, key=lambda s: s[1] - s[0])[2] if open_ else '-'
            out[job, threads.get(tid, '?').rstrip('0123456789_#'), name(ip), on] += 1
    return out, max(1, frames)


# (the first that fits; a job's name, a thread's, a function's)
SYSTEMS = [
    ('waits: workers look for a job', r'^-$', r'redDispatcher', r'^(3811750|3812C90|kernel|ntdll!|kernelbase!|kernel32!)'),
    ('waits: the game thread', r'^(-|\(game thread waits\))$', r'GameThread', r'^(ntdll!|kernel32!|user32!|win32u!|kernel$|\?$|3810460|3811B10|nvwgf2umx|port!.*(game_thread_queues|host_gc|Idle))'),
    ('the OpenXR simulator', r'', r'CVR_XR', r''),
    ('render: draws recorded', r'^(node 35160B0|RenderScene/FlushDrawBuffer)', r'', r''),
    ('render: lists closed and given', r'^CloseAndSubmit', r'', r''),
    ('render: visible things found, packets', r'(TestTargetGroups|_Collect$|^Vis/|DoCull|CollectVisib|^node 33F74F0|Drawables|VisQuer)', r'', r''),
    ('render: the rest', r'(^node |^Render|^RunRender|Render|^\(view|FlowAllocator|SkinningManager|Particles|Shadow|Cascade[sd]_|LightChannel|Decal|Fog)', r'', r''),
    ('transforms', r'(Transform)', r'', r''),
    ('animation', r'(Anim|Skinning|Ragdoll|IK)(?!.*UI)', r'', r''),
    ('physics', r'(Phys|Raycast|Overlap|KickPhysX|Collision|OnSimulate|Vehicle|QueryOnlyBox|ActivatorsMovement|CActivator)', r'', r''),
    ('streaming', r'(Streaming|Sector)(?!.*UI/)', r'', r''),
    ('UI', r'(^UI/|\[U\]|Minimap|Mappin|UI)', r'', r''),
    ('sound', r'(wwise|Sound|Audio|Acoustic)', r'', r''),
    ('people, traffic, AI', r'(Puppet|Crowd|Community|Traffic|AI|Targeting|Senses|Behavior|Attitude|Combat|Scene)', r'', r''),
    ('effects', r'(Effect|FX|Weather)', r'', r''),
    ('the game thread itself', r'', r'GameThread', r''),
    ('other jobs', r'^[^-]', r'', r''),
    ('other threads', r'', r'', r'')]


def systems(a):
    """All folders side by side: a frame's processor time by what of the game it is for."""
    order, table, frames_of = [s[0] for s in SYSTEMS], collections.defaultdict(dict), {}
    rules, known = [(n, *(re.compile(x) for x in r)) for n, *r in SYSTEMS], {}
    for folder in a.folders:
        rows, frames = load(folder)
        work, path = collections.Counter(), collections.Counter()
        for (job, thread, function, on), n in rows.items():
            key = job, thread, function
            if key not in known:
                known[key] = next(n for n, j, t, f in rules if j.search(job) and t.search(thread) and f.search(function))
            work[known[key]] += n
            path[known[key]] += n * on
        for k in order:
            table[k][folder.name] = work[k] * TICK / frames, path[k] * TICK / frames
        frames_of[folder.name] = frames
    names = [f.name for f in a.folders]
    print(f'{"ms of one core a frame (all threads / on the path)":52}' + ''.join(f'{n + " " + str(frames_of[n]):>20}' for n in names))
    for k in sorted(order, key=lambda k: -max(v[0] for v in table[k].values())):
        print(f'{k:52}' + ''.join(f'{table[k][n][0]:12.2f} /{table[k][n][1]:6.2f}' for n in names))
    print(f'{"all":52}' + ''.join(f'{sum(v[n][0] for v in table.values()):12.2f} /{sum(v[n][1] for v in table.values()):6.2f}' for n in names))


def show(a):
    rows, frames = load(a.folder)
    which = dict(job=0, thread=1, function=2)[a.by]
    work, path, inner = collections.Counter(), collections.Counter(), collections.defaultdict(collections.Counter)
    for (job, thread, function, on), n in rows.items():
        if a.job and (a.job != job if a.job == '-' else a.job.lower() not in job.lower()) or a.thread and a.thread.lower() not in thread.lower():
            continue
        key = (job, thread, function)[which]
        work[key] += n
        path[key] += n * on
        inner[key][function if a.by != 'function' else job] += n
    ms = TICK / frames
    print(f'{frames} frames; ms of one core a frame: all {sum(work.values()) * ms:.2f}, on the path {sum(path.values()) * ms:.2f}')
    print(f'{"":58}{"all":>8}{"path":>8}   most of it')
    for key, n in sorted(work.items(), key=lambda x: -x[1])[:a.top]:
        print(f'{key[:57]:58}{n * ms:8.3f}{path[key] * ms:8.3f}   ' + ', '.join(f'{f} {m * ms:.2f}' for f, m in inner[key].most_common(4)))


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    q = p.add_subparsers(dest='what', required=True)
    x = q.add_parser('launch')
    x.add_argument('save', nargs='?', default='AutoSave-4')
    x = q.add_parser('take')
    x.add_argument('--out', type=Path, required=True)
    x.add_argument('--rounds', type=int, default=6)
    x.add_argument('--seconds', type=float, default=2)
    x.add_argument('--mode', type=int, default=0)
    x.add_argument('--move', action='store_true', help='the head goes the route of ab.py')
    x = q.add_parser('show')
    x.add_argument('folder', type=Path)
    x.add_argument('--top', type=int, default=60)
    x.add_argument('--by', default='job', choices=('job', 'function', 'thread'))
    x.add_argument('--job')
    x.add_argument('--thread')
    x = q.add_parser('systems')
    x.add_argument('folders', type=Path, nargs='+')
    a = p.parse_args()
    if a.what == 'launch':
        os.environ.update(CVR_JOB_TIMELINE='1', CVR_CHAIN_TIMELINE='1')
        session.launch(a.save)
    else:
        globals()[a.what](a)


if __name__ == '__main__':
    main()
