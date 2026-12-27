"""How many launches live past the first minutes: survive.py MODE RUNS [--until 240]. Every run is a fresh game in the
neutral pose, then nothing but time; a result line each. Dead is a new report of the engine's crash reporter."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import time

import session

p = argparse.ArgumentParser(description=__doc__)
p.add_argument('mode', type=int)
p.add_argument('runs', type=int)
p.add_argument('--until', type=float, default=240, help='seconds since the process began')
p.add_argument('--set', nargs='*', default=[], help='Name=Value exports, before the mode')
p.add_argument('--shots', type=int, default=0, help='captures taken in the first minute, before and after the mode is set')
p.add_argument('--swing', help='Name=a,b,c: an export taken through these values, one every --every seconds')
p.add_argument('--every', type=float, default=8)
a = p.parse_args()
me = [sys.executable, '-B', str(session.ROOT / 'tools/virtual_geometry/session.py')]
REPORTS = Path(os.environ['LOCALAPPDATA']) / 'REDEngine/ReportQueue'
reports = lambda: {p.name for p in REPORTS.glob('Cyberpunk2077-*')}  # noqa: E731
died = 0
for run in range(a.runs):
    subprocess.run(['taskkill', '/IM', 'CrashReporter.exe', '/F'], capture_output=True)
    begin, before = time.monotonic(), reports()
    subprocess.run(me + ['launch'], capture_output=True)
    result = dict(mode=a.mode, set=a.set, swing=a.swing, shots=a.shots, run=run)
    try:
        g = session.game()
        def capture(n):
            for _ in range(n):
                try:
                    session.shot('survive', dict(yaw=0., pitch=0., roll=0., pos=(0., 1.7, 0.)))
                except TimeoutError:  # the simulator misses one now and then
                    result['missed'] = result.get('missed', 0) + 1
        capture(a.shots // 3)
        for item in a.set:
            name, value = item.split('=')
            g.set32(session.full(name), int(value, 0))
        g.set32('CyberpunkVR_VirtualGeometryMode', a.mode)
        session.sim().head()
        capture(a.shots - a.shots // 3)
        frames = -1
        swing = 0
        while time.monotonic() - begin < a.until:
            time.sleep(2)
            if a.swing and (time.monotonic() - begin) // a.every != swing:
                swing = (time.monotonic() - begin) // a.every
                name, values = a.swing.split('=')
                values = values.split(',')
                g.set32(session.full(name), int(values[int(swing) % len(values)]))
            now = g.ring_counts()[1]
            if now == frames:
                raise RuntimeError('no new frames')
            frames = now
        result['frames'] = frames
    except Exception as e:
        result['why'] = f'{type(e).__name__}: {e}'
        time.sleep(12)
    new = sorted(reports() - before)
    result.update(alive=not new and 'why' not in result, report=new)
    died += bool(new)
    result['seconds'] = round(time.monotonic() - begin, 1)
    print(json.dumps(result), flush=True)
    subprocess.run(me + ['close'], capture_output=True)
    time.sleep(4)
print(f'mode {a.mode}: {died} of {a.runs} died', flush=True)
