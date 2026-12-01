"""play_test.py -- a played stretch measured on the game that runs now (devgame's session, or --pid): the load taken off
(dev `carry`), a gun drawn (dev `weapon`), then windows of sprinting with the head turning, sprinting with dashes,
turning on the spot, swapping weapons with Y taps standing and sprinting (no teleports: a hop makes the game stream or load what a player's run does not) -- every game frame of the frame profiler AND every display cycle
the port submitted to the runtime (CyberpunkVR_XrProjectionCycles polled each millisecond): the submission rate, its
gaps (a cycle later than 25 / 50 / 100 ms after the one before is a freeze in the headset even when the game's own frame
rate holds), the share of repeated cycles, and the port log's [framegen] lines. Without the simulator (a headset's
runtime: --no-sim) the sticks come from the port's bounded test pad (tools/mp/testpad.py) and the head is the player's.
The player is made invulnerable (dev `god`) and the police are set on them (dev `wanted 3`, called off at the end).

    py -3.13 -B tools/vr_bench/play_test.py --label x [--pid N] [--no-sim] [--weapon Items.Preset_Copperhead_Default] [--swaps-only] [--etw]

Results: build/vr-bench/<stamp>-play-<label>/play.json.
"""
import argparse
import collections
import datetime
import json
import math
import shutil
import subprocess
import statistics
import sys
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / 'tools/vr_bench'), str(ROOT / 'tools/sim_harness'), str(ROOT / 'tools/quickboot_tests'), str(ROOT / 'tools/mp')]
import vr_bench as vb  # noqa: E402
import hitch_bench as hb  # noqa: E402

TAG = __import__('re').compile(r'(\[[a-z][a-z0-9 _-]{1,24}\])')



class Submissions(threading.Thread):
    """The runtime's display cycles as the port counts them, polled every millisecond: (time, cycles, repeats)."""

    def __init__(self, game):
        super().__init__(daemon=True)
        self.game, self.samples, self.stop_flag = game, [], False
        self.a_cycles, self.a_repeats = game.addr('CyberpunkVR_XrProjectionCycles'), game.addr('CyberpunkVR_XrRepeatCycles')

    def run(self):
        last = None
        while not self.stop_flag:
            try:
                c = int.from_bytes(self.game.read(self.a_cycles, 8), 'little')
                r = int.from_bytes(self.game.read(self.a_repeats, 8), 'little')
            except OSError:
                break
            if c != last:
                self.samples.append((time.perf_counter(), c, r))
                last = c
            time.sleep(0.001)

    def window(self, t0, t1):
        s = [x for x in self.samples if t0 <= x[0] <= t1]
        if len(s) < 3:
            return dict(cycles=0)
        gaps = [(b[0] - a[0]) * 1000 / max(1, b[1] - a[1]) if b[1] - a[1] == 1 else (b[0] - a[0]) * 1000
                for a, b in zip(s, s[1:])]
        cycles = s[-1][1] - s[0][1]
        seconds = s[-1][0] - s[0][0]
        return dict(cycles=cycles, rate=cycles / max(1e-6, seconds), p50=statistics.median(gaps), max=max(gaps),
                    over25=sum(g > 25 for g in gaps), over50=sum(g > 50 for g in gaps), over100=sum(g > 100 for g in gaps),
                    repeatShare=(s[-1][2] - s[0][2]) / max(1, cycles))


class Sticks(threading.Thread):
    """The port's bounded test pad (tools/mp/testpad.py) held at the wanted sticks: rewritten every 0.3 s, each value
    living 1.5 s, so a lost test lets go by itself. On a headset's runtime the game reads the pad only in front."""

    def __init__(self, pid):
        super().__init__(daemon=True)
        from testpad import Pad
        self.pad, self.left, self.right, self.running = Pad(pid), (0.0, 0.0), (0.0, 0.0), True
        self.pad.front()
        self.start()

    def set(self, left=None, right=None):
        if left is not None:
            self.left = left
        if right is not None:
            self.right = right

    def run(self):
        while self.running:
            self.pad.stick(*self.left, seconds=1.5)
            self.pad.stick(*self.right, seconds=1.5, right=True)
            time.sleep(0.3)

    def stop(self):
        self.running = False
        self.pad.stick(0.0, 0.0, seconds=0.1)
        self.pad.stick(0.0, 0.0, seconds=0.1, right=True)


def main():
    p = argparse.ArgumentParser(description=__doc__.split('\n\n')[0])
    p.add_argument('--label', required=True)
    p.add_argument('--pid', type=int)
    p.add_argument('--no-sim', action='store_true')
    p.add_argument('--weapon', default='Items.Preset_Copperhead_Default')
    p.add_argument('--swap-weapons', default='Items.Preset_Unity_Default,Items.Preset_Carnage_Default')
    p.add_argument('--swaps-only', action='store_true', help='only the still and the swap windows')
    p.add_argument('--etw', action='store_true', help='wpr CPU + DiskIO + FileIO over the windows, hitch.json for hitch_etw.py')
    a = p.parse_args()
    import devgame
    pid = a.pid or json.loads(devgame.STATE.read_text(encoding='utf-8'))['pid']
    devgame.MARKER.write_text('play test\n', encoding='utf-8')
    game = vb.Game(pid)
    sim = None if a.no_sim else __import__('simxr').Sim(pid, focus_away=True)
    pad = Sticks(pid) if a.no_sim else None
    stamp = datetime.datetime.now().strftime('%Y%m%d-%H%M%S')
    out = vb.OUT_ROOT / f'{stamp}-play-{a.label}'
    out.mkdir(parents=True, exist_ok=True)
    say = lambda text: print(text, flush=True)
    # three guns in the slots for the swaps (Y taps cycle them), the one in the hands drawn last
    starts = ['god', 'carry 10000'] + [f'equip {w}' for w in a.swap_weapons.split(',') if w] + [f'weapon {a.weapon}', 'wanted 3']
    for c in starts:
        say('  ' + str(devgame.cmd(c, timeout=30)).strip().splitlines()[-1][:150])
    time.sleep(5)
    etw_live = False
    if a.etw:
        # the run's DLL and PDB beside its trace (hitch_etw.py names the port's frames with them)
        (out / 'symbols').mkdir(exist_ok=True)
        for f in (vb.DLL, vb.DLL.with_suffix('.pdb')):
            if f.exists():
                shutil.copy2(f, out / 'symbols' / f.name)
        subprocess.run(['wpr.exe', '-cancel'], capture_output=True)
        r = subprocess.run(['wpr.exe', '-start', 'CPU', '-start', 'DiskIO', '-start', 'FileIO', '-filemode'], capture_output=True, text=True)
        if r.returncode:
            raise SystemExit(f'wpr -start failed: {r.stdout.strip()} {r.stderr.strip()}')
        etw_live = True
        say('  ETW on (wpr CPU + DiskIO + FileIO)')
    clock_start = hb.clock_pair()
    subs = Submissions(game)
    subs.start()
    head = dict(on=False)

    def sweep():
        t0 = time.perf_counter()
        while not subs.stop_flag:
            if sim and head['on']:
                t = time.perf_counter() - t0
                sim.head(yaw=60.0 * math.sin(2 * math.pi * t / 2.5), pitch=10.0 * math.sin(2 * math.pi * t / 1.7))
            time.sleep(1 / 60)
    threading.Thread(target=sweep, daemon=True).start()
    windows = []

    def window(name, seconds, setup=None, head_on=False):
        if setup:
            setup()
        head['on'] = head_on
        p0, log0, t0 = game.profile_count(), hb.log_size(), time.perf_counter()
        time.sleep(seconds)
        t1 = time.perf_counter()
        frames = hb.profile_records(game, p0, game.profile_count())
        w = dict(name=name, game=hb.window_stats(frames), xr=subs.window(t0, t1), frames=frames)
        with open(hb.PORT_LOG, 'rb') as f:
            f.seek(log0)
            text = f.read().decode('utf-8', errors='replace')
        w['log'] = [l.strip() for l in text.splitlines() if '[framegen]' in l or 'in a step' in l]
        # the port log's lines by their tag: what work a window set off (a swap's holsters, rigs, PSO builds)
        tags = collections.Counter(m.group(1) for m in map(TAG.search, text.splitlines()) if m)
        w['tags'] = dict(tags.most_common(12))
        g, x = w['game'], w['xr']
        say(f'{name:>16} | game {g.get("fps", 0):5.1f} fps max {g.get("max", 0):6.1f} ms hitches {g.get("hitches")} '
            f'>100 {g.get("over100")} | submit {x.get("rate", 0):5.1f}/s p50 {x.get("p50", 0):5.1f} max {x.get("max", 0):6.1f} ms '
            f'>25 {x.get("over25")} >50 {x.get("over50")} >100 {x.get("over100")} repeat {100 * x.get("repeatShare", 0):4.1f}% '
            f'| fg log {sum("[framegen]" in l for l in w["log"])}')
        say(f'{"":>18}tags ' + ', '.join(f'{k} {v}' for k, v in list(w['tags'].items())[:8]))
        for l in [l for l in w['log'] if '[framegen]' in l][:4]:
            say(f'{"":>18}{l[:150]}')
        windows.append(w)

    def finish():
        subs.stop_flag = True
        if sim:
            sim.head(yaw=0.0)
        if pad:
            pad.stop()
        if etw_live:
            etl = out / 'trace.etl'
            subprocess.run(['wpr.exe', '-stop', str(etl)], capture_output=True, text=True)
            say(f'  ETW saved: {etl} ({etl.stat().st_size / 1e6:.0f} MB)' if etl.exists() else '  ETW stop failed')
            # the frames as hitch_bench writes them, for tools/vr_bench/hitch_etw.py
            (out / 'hitch.json').write_text(json.dumps(dict(meta=dict(pid=pid, label=a.label, clockStart=clock_start),
                                                          windows=[dict(name=w['name'], frames=w['frames']) for w in windows])), encoding='utf-8')
        devgame.cmd('wanted 0', timeout=20)
        (out / 'play.json').write_text(json.dumps(dict(label=a.label, dll=vb.sha(vb.DLL), windows=windows), indent=1), encoding='utf-8')
        say(f'results: {out}')

    stick = (lambda x, y: sim.stick('left', x, y)) if sim else (lambda x, y: pad.set(left=(x, y)))
    turn = (lambda x: sim.stick('right', x, 0.0)) if sim else (lambda x: pad.set(right=(x, 0.0)))
    right = (lambda x, y: sim.stick('right', x, y)) if sim else (lambda x, y: pad.set(right=(x, y)))
    # a Y tap as the player's (under the port's wheel hold of 300 ms: the game's weapon switch)
    tap_y = (lambda: sim.tap('left', 'y', hold=0.15)) if sim else (lambda: pad.pad.buttons(0x8000, seconds=0.15))
    swap_stop = dict(on=False)

    def swapping(every):
        swap_stop['on'] = True
        while swap_stop['on']:
            tap_y()
            time.sleep(every)

    # no teleports: the player runs from where the save stands, turning to stay off the walls
    window('still', 6)
    window('swaps still', 12, lambda: threading.Thread(target=swapping, args=(1.0,), daemon=True).start(), head_on=True)
    swap_stop['on'] = False
    time.sleep(1.5)
    window('swaps+sprint', 12, lambda: (stick(0.0, 1.0), turn(0.25), threading.Thread(target=swapping, args=(1.1,), daemon=True).start()), head_on=True)
    swap_stop['on'] = False
    stick(0.0, 0.0)
    turn(0.0)
    if a.swaps_only:
        window('still after', 6)
        finish()
        return
    window('sprint+head', 10, lambda: (stick(0.0, 1.0), turn(0.25)), head_on=True)
    turn(0.0)
    window('sprint back', 8, lambda: (stick(0.0, 1.0), turn(-0.3)), head_on=True)
    turn(0.0)
    # sprint with a dash (the right stick up to the stop) every 1.5 s
    dash_stop = dict(on=True)

    def dashing():
        while dash_stop['on']:
            time.sleep(1.3)
            right(0.0, 1.0)
            time.sleep(0.2)
            right(0.0, 0.0)
    window('sprint+dash', 10, lambda: (stick(0.0, 1.0), threading.Thread(target=dashing, daemon=True).start()), head_on=True)
    dash_stop['on'] = False
    stick(0.0, 0.0)
    window('turn on spot', 8, lambda: turn(0.5), head_on=True)
    turn(0.0)
    window('still after', 6)
    finish()


if __name__ == '__main__':
    main()
