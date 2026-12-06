"""HITCH BENCH: the frames the world's streaming freezes -- short teleports (no loading screen) and fast head turns.

    py -3.13 -B tools/vr_bench/hitch_bench.py --label x [--save AutoSave-4] [--hops "roof:-1182,1266;home;..."]
                                              [--etw] [--setting Name=Value]

One owned launch into the save (as vr_bench run), then a sequence of windows, each:
  a hop -- the port's development command (dev_cmd.rs, the marker cvr_dev_commands beside the exe for this run):
           `roof:x,y` the highest flat roof within 20 m of (x, y) (its collision must be streamed in: ~150 m from
           the player works, 250 m does not), `open` the open City Center roof, `tp:x,y,z` that point, `home` the
           save's start, `none` no hop (a turn in a streamed scene: the reference);
  then 1 s still, the simulator's yaw_fast (6 s, 283 deg/s peak: the view sweeps what has not streamed yet), 1.5 s still.
Every frame of every window is kept (the plugin's frame profiler: Present QPC, interval, the render graph's CPU and
path, the game thread's frame, the GPU frame), with the QPC <-> system time pair that places the frames on an ETW
trace's clock. --etw records the whole sequence with wpr (CPU sampling and context switches with stacks, disk and file
I/O, hard faults: tools/vr_bench/hitch_etw.py analyses it after the game is closed: which threads and processes ran,
waited and read in the hitch frames).

Results: build/vr-bench/<stamp>-hitch-<label>/hitch.json (+ trace.etl with --etw) and summary.md.
"""
import argparse
import ctypes as c
import datetime
import json
import shutil
import statistics
import subprocess
import time
from pathlib import Path

import vr_bench as vb
import etw_cpu
import telegram

DEV_MARKER = vb.EXE.parent / 'cvr_dev_commands'
DEV_FILE = vb.PLUGIN_LOG / 'dev_cmd.txt'
PORT_LOG = vb.PLUGIN_LOG / 'cyberpunkvrport.log'
# AutoSave-4's player position (its metadata): the start the "home" hop returns to
HOME = {'AutoSave-4': (-1432.07, 1265.90, 23.09)}
# short hops round the save's street (the highest flat roof within 20 m of a point 150 m away: up to ~200 m), then the
# long one -- the open City Center roof (870 m) and back
DEFAULT_HOPS = 'none;roof:-1282,1266;roof:-1432,1416;roof:-1582,1266;roof:-1432,1116;home;open;home;none'

_k = c.WinDLL('kernel32')


def qpc():
    v = c.c_int64()
    _k.QueryPerformanceCounter(c.byref(v))
    return v.value


def qpc_frequency():
    v = c.c_int64()
    _k.QueryPerformanceFrequency(c.byref(v))
    return v.value


def clock_pair():
    """(QPC, system time in 100 ns since 1601) read together: the tightest of 20 tries."""
    best = None
    for _ in range(20):
        a = qpc()
        t = etw_cpu.filetime_now()
        b = qpc()
        if best is None or b - a < best[2]:
            best = (a + (b - a) // 2, t, b - a)
    return dict(qpc=best[0], filetime=best[1], qpcFrequency=qpc_frequency())


def log_size():
    try:
        return PORT_LOG.stat().st_size
    except OSError:
        return 0


def port_log_count(start, needle):
    """How many lines with `needle` the port's log got since byte `start`."""
    try:
        with open(PORT_LOG, 'rb') as f:
            f.seek(start)
            return f.read().decode('utf-8', errors='replace').count(needle)
    except OSError:
        return None


def dev(command, timeout=20.0):
    """Runs one development command; returns its "[dev]" answer line (the port polls the file twice a second).

    The port deletes the file when it has read it: a command waits for the one before it to be taken (one written over
    another before the port read it is lost), and its answer is the first "[dev] <its first word>" line after it -- a
    late line of something else is not its answer -- or, without one 1.5 s after it was taken, the first "[dev]" line.
    """
    deadline = time.monotonic() + timeout
    while DEV_FILE.exists() and time.monotonic() < deadline:
        time.sleep(0.02)
    start = log_size()
    tmp = DEV_FILE.with_suffix('.tmp')
    tmp.write_text(command + '\n', encoding='ascii')
    tmp.replace(DEV_FILE)
    sent = qpc()
    word = command.split()[0] if command.split() else ''
    taken = None
    while time.monotonic() < deadline:
        time.sleep(0.05)
        if taken is None and not DEV_FILE.exists():
            taken = time.monotonic()
        try:
            with open(PORT_LOG, 'rb') as f:
                f.seek(start)
                text = f.read().decode('utf-8', errors='replace')
        except OSError:
            continue
        answers = [line.split('[dev]', 1)[1].strip() for line in text.splitlines() if '[dev]' in line]
        mine = [a for a in answers if word and a.startswith(word)]
        if mine:
            return dict(command=command, answer=mine[0], sentQpc=sent, answerQpc=qpc())
        if answers and taken is not None and time.monotonic() - taken > 1.5:
            return dict(command=command, answer=answers[0], sentQpc=sent, answerQpc=qpc())
    raise TimeoutError(f'no "[dev]" answer to {command!r} (is the marker {DEV_MARKER} in place?)')


def exe_base(game):
    """The game executable's base in its process (the first module EnumProcessModulesEx lists)."""
    psapi = c.WinDLL('psapi', use_last_error=True)
    psapi.EnumProcessModulesEx.argtypes = [c.c_void_p, c.c_void_p, c.c_uint32, c.POINTER(c.c_uint32), c.c_uint32]
    handles = (c.c_void_p * 1)()
    needed = c.c_uint32()
    if not psapi.EnumProcessModulesEx(game.h, handles, c.sizeof(handles), c.byref(needed), 3):
        raise c.WinError(c.get_last_error())
    return handles[0]


def peek(game, specs):
    """Values of the game's globals, 'rva:struct-format' each (e.g. 0x3BF6FA0:I): {spec: value}."""
    import struct
    if not specs:
        return {}
    base = exe_base(game)
    out = {}
    for spec in specs:
        rva, _, fmt = spec.partition(':')
        fmt = '<' + (fmt or 'I')
        out[spec] = struct.unpack(fmt, game.read(base + int(rva, 0), struct.calcsize(fmt)))
    return out


def read_exports(pid, specs):
    """The plugin's 64-bit counters, 'Name' or 'Name[n]' (n of them) each: {spec: [values]}."""
    out = {}
    for spec in specs:
        name = spec.split('[')[0]
        n = int(spec.split('[')[1].rstrip(']')) if '[' in spec else 1
        try:
            g = vb.Game(pid, symbols=[name])
        except RuntimeError:   # a build without that export
            out[spec] = None
            continue
        try:
            out[spec] = [g.u64(name, i) for i in range(n)]
        finally:
            g.close()
    return out


def hop_command(hop, home):
    kind, _, rest = hop.partition(':')
    if kind == 'none':
        return None
    if kind == 'home':
        return 'teleport %.2f %.2f %.2f' % home
    if kind == 'open':   # dev_cmd.rs' open City Center roof
        return 'roof'
    if kind == 'roof':
        x, y = (float(v) for v in rest.split(','))
        return f'roof {x:.1f} {y:.1f}'
    if kind == 'tp':
        x, y, z = (float(v) for v in rest.split(','))
        return f'teleport {x:.2f} {y:.2f} {z:.2f}'
    raise SystemExit(f'unknown hop {hop!r}')


def profile_records(game, start, end):
    """The frame profiler's records [start, end) with the Present QPC (vr_bench's reader drops it)."""
    if end <= start:
        return []
    start = max(start, end - vb.PROFILE_RING)
    raw = game.read(game.addr('CyberpunkVR_FrameProfileRing'), vb.PROFILE_RECORD.size * vb.PROFILE_RING)
    out = []
    for i in range(start, end):
        v = vb.PROFILE_RECORD.unpack_from(raw, (i % vb.PROFILE_RING) * vb.PROFILE_RECORD.size)
        out.append(dict(present=v[0], interval=v[1] / 1000, renderCpu=v[2] / 1000, renderSpan=v[3] / 1000, nodes=v[4],
                        game=v[5] / 1000, gpu=v[6] / 1000, once=v[7], twice=v[8]))
    return out


def hitch_threshold(intervals):
    """A hitch: a frame over twice the window's median interval and at least 12 ms over it."""
    m = statistics.median(intervals)
    return max(2.0 * m, m + 12.0)


def window_stats(frames):
    iv = [f['interval'] for f in frames]
    if len(iv) < 10:
        return dict(frames=len(iv))
    limit = hitch_threshold(iv)
    hitches = [f for f in frames if f['interval'] > limit]
    m = statistics.median(iv)
    srt = sorted(iv)
    p = lambda q: srt[min(len(srt) - 1, int(q * len(srt)))]
    return dict(frames=len(iv), seconds=sum(iv) / 1000, fps=1000 * len(iv) / max(1e-6, sum(iv)), p50=m, p99=p(0.99),
                max=max(iv), threshold=limit, hitches=len(hitches), over50=sum(v > 50 for v in iv),
                over100=sum(v > 100 for v in iv), excessMs=sum(f['interval'] - m for f in hitches),
                worst=[dict(interval=f['interval'], game=f['game'], renderCpu=f['renderCpu'],
                            renderSpan=f['renderSpan'], gpu=f['gpu'])
                       for f in sorted(hitches, key=lambda f: -f['interval'])[:5]])


def render_summary(result):
    m = result['meta']
    lines = [f'hitch bench "{m["label"]}" ({m["save"]}) | DLL {m["dll"][:12]}', '',
             'window                         frames   fps   p50    p99    max  hitches >50 >100  excess ms  load']
    for w in result['windows']:
        s = w['stats']
        if 'p50' not in s:
            lines.append(f'{w["name"][:30]:30s} {s.get("frames", 0):6d}  (too few frames)')
            continue
        lines.append(f'{w["name"][:30]:30s} {s["frames"]:6d} {s["fps"]:5.1f} {s["p50"]:5.1f} {s["p99"]:6.1f} '
                     f'{s["max"]:6.1f} {s["hitches"]:7d} {s["over50"]:3d} {s["over100"]:4d} {s["excessMs"]:9.0f}'
                     f'  {w.get("loadingScreens", "-")}' + ('  (trajectory timeout)' if w.get('trajectoryTimeout') else ''))
    for w in result['windows']:
        for f in w['stats'].get('worst', [])[:3]:
            lines.append(f'  {w["name"][:24]:24s} {f["interval"]:6.1f} ms: GT {f["game"]:5.1f}  render CPU '
                         f'{f["renderCpu"]:5.1f} path {f["renderSpan"]:5.1f}  GPU {f["gpu"]:5.1f}')
    if result.get('etw'):
        lines += ['', f'ETW trace: {result["etw"].get("etl")}']
    return '\n'.join(lines)


def run(args):
    problems = [p for p in vb.preflight() if not (args.any_dll and 'differs from the build' in p)]
    if problems:
        raise SystemExit('preflight:\n  ' + '\n  '.join(problems))
    home = HOME.get(args.save)
    hops = [h.strip() for h in args.hops.split(';') if h.strip()]
    if any(h == 'home' for h in hops) and not home:
        raise SystemExit(f'no home position known for {args.save}')
    stamp = datetime.datetime.now().strftime('%Y%m%d-%H%M%S')
    out = vb.OUT_ROOT / f'{stamp}-hitch-{args.label}'
    out.mkdir(parents=True, exist_ok=True)
    state = out / 'launch-state.json'
    meta = dict(label=args.label, stamp=stamp, save=args.save, dll=vb.sha(vb.DLL), hops=hops, note=args.note,
                ini=vb.ini_values({'xr_engine_stereo', 'xr_framegen', 'xr_fps_cap', 'xr_osr', 'xr_afw'}),
                launcher=vb.ini_values({'width', 'height', 'custom_res'}, vb.PORT / 'config/vrport-launcher.ini'))
    result = dict(meta=meta, windows=[])
    if args.telegram:
        telegram.send(f'hitch bench "{args.label}": старт ({args.save}, {len(hops)} окон)')
    settings_original = vb.apply_settings(args.setting)
    marker_made = not DEV_MARKER.exists()
    DEV_MARKER.write_text('hitch bench\n', encoding='ascii')
    DEV_FILE.unlink(missing_ok=True)
    game = None
    launched = False
    etw_live = False
    try:
        vb.live('launch', state, '--timeout', '300', '--save', args.save, timeout=420)
        launched = True
        launch_state = json.loads(state.read_text(encoding='utf-8'))
        if launch_state.get('startup', {}).get('awaitingContinue'):
            vb.live('continue', state, '--timeout', '90', timeout=150)
        pid = json.loads(state.read_text(encoding='utf-8'))['pid']
        meta['pid'] = pid
        game = vb.Game(pid)
        vb.log(f'settling {args.settle:.0f} s (streaming)')
        time.sleep(args.settle)
        meta['warmUp'] = vb.wait_steady(game)
        meta['ping'] = dev('ping')
        meta['peek'] = peek(game, args.peek)
        if meta['peek']:
            vb.log(f'peek: {meta["peek"]}')
        base = vb.sim_base()
        ident = int(time.time()) % 100000
        if args.etw:
            # the port's DLL and PDB of this run beside its trace: hitch_etw.py names the port's frames with them
            # (the installed pair has moved on by the time an older trace is analysed again)
            symbols = out / 'symbols'
            symbols.mkdir(exist_ok=True)
            for f in (vb.DLL, vb.DLL.with_suffix('.pdb')):
                if f.exists():
                    shutil.copy2(f, symbols / f.name)
            subprocess.run(['wpr.exe', '-cancel'], capture_output=True)
            r = subprocess.run(['wpr.exe', '-start', 'CPU', '-start', 'DiskIO', '-start', 'FileIO', '-filemode'],
                               capture_output=True, text=True)
            if r.returncode:
                raise RuntimeError(f'wpr -start failed: {r.stdout.strip()} {r.stderr.strip()}')
            etw_live = True
            vb.log('ETW on (wpr CPU + DiskIO + FileIO)')
        meta['clockStart'] = clock_pair()
        for i, hop in enumerate(hops):
            name = f'{i}:{hop}'
            vb.log(f'window {name}')
            p0 = game.profile_count()
            log0 = log_size()
            w = dict(name=name, hop=hop, startQpc=qpc())
            command = hop_command(hop, home)
            if command:
                w['dev'] = dev(command)
                vb.log(f'  {w["dev"]["answer"]}')
            time.sleep(args.before)
            ident += 1
            w['turnQpc'] = qpc()
            seconds = vb.play(args.traj, base, ident)
            try:
                vb.wait_done(ident, seconds + 15)
            except TimeoutError:
                # the simulator's trajectory runs on the XR thread's display clock: it stops when that thread does;
                # the window is kept (its frames show what the game did) and the head put back for the next one
                w['trajectoryTimeout'] = True
                vb.log('  the trajectory did not finish (kept, the head put back)')
                vb.sim_send('head_pose_command.json', json.dumps(dict(x=base['x'], y=base['y'], z=base['z'],
                                                                      yaw=base['yaw'], pitch=base['pitch'], roll=base['roll'])))
            w['turnEndQpc'] = qpc()
            time.sleep(args.after)
            p1 = game.profile_count()
            w['endQpc'] = qpc()
            w['loadingScreens'] = port_log_count(log0, '[loading-screen] up')
            w['frames'] = profile_records(game, p0, p1)
            if p1 - p0 > vb.PROFILE_RING:
                w['lostFrames'] = p1 - p0 - vb.PROFILE_RING
            w['stats'] = window_stats(w['frames'])
            s = w['stats']
            vb.log(f'  {s.get("frames")} frames  fps {s.get("fps", 0):.1f}  max {s.get("max", 0):.1f} ms  '
                   f'hitches {s.get("hitches")}  >50 {s.get("over50")}  >100 {s.get("over100")}')
            result['windows'].append(w)
        meta['clockEnd'] = clock_pair()
        meta['peekEnd'] = peek(game, args.peek)
        meta['exports'] = read_exports(pid, args.export)
        if meta['exports']:
            vb.log(f'exports: {meta["exports"]}')
        if etw_live:
            etl = out / 'trace.etl'
            r = subprocess.run(['wpr.exe', '-stop', str(etl)], capture_output=True, text=True)
            etw_live = False
            result['etw'] = dict(etl=str(etl), ok=r.returncode == 0 and etl.exists())
            vb.log(f'ETW saved: {etl} ({etl.stat().st_size / 1e6:.0f} MB)' if etl.exists() else 'ETW stop failed')
        vb.sim_send('head_pose_command.json', json.dumps(dict(x=base['x'], y=base['y'], z=base['z'], yaw=base['yaw'],
                                                              pitch=base['pitch'], roll=base['roll'])))
    finally:
        if etw_live:
            subprocess.run(['wpr.exe', '-cancel'], capture_output=True)
        if game:
            game.close()
        if launched or state.exists():
            try:
                vb.live('close', state, timeout=120)
            except Exception as error:
                vb.log(f'close failed: {error}')
        vb.restore_settings(settings_original)
        if marker_made:
            DEV_MARKER.unlink(missing_ok=True)
        DEV_FILE.unlink(missing_ok=True)
        (out / 'hitch.json').write_text(json.dumps(result), encoding='utf-8')
    summary = render_summary(result)
    (out / 'summary.md').write_text(summary, encoding='utf-8')
    print(summary)
    vb.log(f'results: {out}')
    if args.telegram:
        telegram.send(summary)
    return out


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--summarize', type=Path, help="only print (and write) the summary of a run's hitch.json")
    p.add_argument('--label')
    p.add_argument('--save', default='AutoSave-4')
    p.add_argument('--hops', default=DEFAULT_HOPS)
    p.add_argument('--traj', default='yaw_fast')
    p.add_argument('--before', type=float, default=1.0, help='seconds still after the hop, before the turn')
    p.add_argument('--after', type=float, default=1.5, help='seconds still after the turn')
    p.add_argument('--settle', type=float, default=12.0)
    p.add_argument('--etw', action='store_true', help='wpr CPU + context switches + disk / file I/O over the sequence')
    p.add_argument('--setting', action='append', default=[])
    p.add_argument('--peek', action='append', default=[], help="a game global read after the warm-up and at the end, "
                   "'rva:struct-format' (e.g. 0x3BF6FA0:I)")
    p.add_argument('--export', action='append', default=[], help="a plugin u64 counter read at the end, 'Name' or "
                   "'Name[n]' (e.g. CyberpunkVR_ArchiveReadPoolCounts[2])")
    p.add_argument('--note', default='')
    p.add_argument('--any-dll', action='store_true')
    p.add_argument('--no-telegram', dest='telegram', action='store_false')
    a = p.parse_args()
    if a.summarize:
        result = json.loads((a.summarize / 'hitch.json').read_text(encoding='utf-8'))
        summary = render_summary(result)
        (a.summarize / 'summary.md').write_text(summary, encoding='utf-8')
        print(summary)
        return
    if not a.label:
        p.error('--label is required')
    run(a)


if __name__ == '__main__':
    main()
