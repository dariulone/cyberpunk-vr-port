"""headset_frames.py -- every frame of a launch on the OpenXR runtime that is active (a real headset's: Virtual Desktop,
SteamVR, ...), no simulator: launch into a save, then windows of N seconds each with the frame profiler's records
(Present interval, game frame, render CPU, GPU) and the window's hitches (hitch_bench's rule: over twice the median
and at least 12 ms over it), plus the port log's [framegen] lines written during the window (generation resets, the
generator recreated) -- what a player's session freezes on, measured where the simulator does not show it.

    py -3.13 -B tools/vr_bench/headset_frames.py --label x [--save ManualSave-491] [--windows 6] [--seconds 10]
                                                 [--keep-open]

The game is closed at the end unless --keep-open. Results: build/vr-bench/<stamp>-headset-<label>/frames.json.
"""
import argparse
import datetime
import json
import time

import vr_bench as vb
import hitch_bench as hb


def log_lines_since(offset, needle):
    try:
        with open(hb.PORT_LOG, 'rb') as f:
            f.seek(offset)
            text = f.read().decode('utf-8', errors='replace')
    except OSError:
        return []
    return [line for line in text.splitlines() if needle in line]


def main():
    p = argparse.ArgumentParser(description=__doc__.split('\n\n')[0])
    p.add_argument('--label', required=True)
    p.add_argument('--save', default='ManualSave-491')
    p.add_argument('--windows', type=int, default=6)
    p.add_argument('--seconds', type=float, default=10.0)
    p.add_argument('--settle', type=float, default=12.0)
    p.add_argument('--keep-open', action='store_true')
    a = p.parse_args()
    stamp = datetime.datetime.now().strftime('%Y%m%d-%H%M%S')
    out = vb.OUT_ROOT / f'{stamp}-headset-{a.label}'
    out.mkdir(parents=True, exist_ok=True)
    state = out / 'launch-state.json'
    result = dict(label=a.label, save=a.save, dll=vb.sha(vb.DLL), windows=[],
                  ini=vb.ini_values({'xr_engine_stereo', 'xr_framegen', 'xr_framegen_backend', 'xr_fps_cap'}))
    vb.live('launch', state, '--timeout', '300', '--save', a.save, timeout=420)
    try:
        if json.loads(state.read_text(encoding='utf-8')).get('startup', {}).get('awaitingContinue'):
            vb.live('continue', state, '--timeout', '90', timeout=150)
        pid = json.loads(state.read_text(encoding='utf-8'))['pid']
        game = vb.Game(pid)
        vb.log(f'settling {a.settle:.0f} s')
        time.sleep(a.settle)
        for i in range(a.windows):
            p0, log0 = game.profile_count(), hb.log_size()
            time.sleep(a.seconds)
            frames = hb.profile_records(game, p0, game.profile_count())
            w = hb.window_stats(frames)
            w['framegen'] = log_lines_since(log0, '[framegen]')
            w['report'] = game.frame_report()
            result['windows'].append(w)
            vb.log(f'window {i}: {w.get("frames")} frames  fps {w.get("fps", 0):.1f}  p50 {w.get("p50", 0):.1f}  '
                   f'max {w.get("max", 0):.1f} ms  hitches {w.get("hitches")}  >50 {w.get("over50")}  '
                   f'>100 {w.get("over100")}  excess {w.get("excessMs", 0):.0f} ms  [framegen] lines {len(w["framegen"])}')
            for line in w['framegen'][:6]:
                vb.log(f'    {line.strip()[:160]}')
    finally:
        (out / 'frames.json').write_text(json.dumps(result, indent=1), encoding='utf-8')
        if not a.keep_open:
            vb.live('close', state, timeout=120)
    vb.log(f'results: {out}')


if __name__ == '__main__':
    main()
