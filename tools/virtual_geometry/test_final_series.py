"""test_final_series.py -- the reader of the final series against windows that are not what they say: test_final_series.py [--out LOG].

A made-up window of 40 frames, known to the microsecond, is read right; every way of spoiling it is refused, and says why. So
are a counter of frames that stands still, a game that has not come to rest, and another plugin, game, simulator, profile or
plan than the frozen one."""
import argparse
import copy
import json
import sys
import tempfile
from pathlib import Path

import final_series as f

QPF, N = 10_000_000, 40


def window(mode=7):
    """Frames of 31 ms; of each 2 submissions to one queue and one, half as long, beside them to another."""
    ms = QPF // 1000
    at = [50 * ms + i * 31 * ms for i in range(N + 1)]
    records = [dict(present=p, interval=31.0, gpu=29.0) for p in at]
    rows = [0] * (f.Meter.ROW * f.Meter.ROWS)
    for i, p in enumerate(at):
        clock = p + 300
        of7 = (700, 260_000, 700, 25, 90) if mode == 7 else (0, 0, 0, 0, 0)
        row = [1000 + i, 1200, 500_000, *of7, clock & 0xFFFFFFFF, clock >> 32, 725 * i, 0, 0, 0, 0, 0]
        rows[(1000 + i) * f.Meter.ROW:(1001 + i) * f.Meter.ROW] = row
    timeline = []
    for i, p in enumerate(at):
        timeline.append((2, 0, p + 200, p + 200, 0, 0))
        if i < N:  # the card's clock: 25 MHz, 0 at the processor's 0
            us = lambda x: int((p / QPF * 1e6 + x) * 25)  # noqa: E731
            timeline += [(0 | 3 << 8, 0xA, p + 5 * ms, p + 5 * ms, us(6000), us(16000)), (1 | 1 << 8, 0xB, p + 6 * ms, p + 6 * ms, us(12000), us(20000)), (0 | 2 << 8, 0xA, p + 9 * ms, p + 9 * ms, us(24000), us(33000))]
    paths = {p: (21.5, 0.0, 125.0) for p in at}
    return dict(mode=mode, records=records, rows=rows, timeline=timeline, calibration=(25_000_000, 0, 0, 25_000_000, 0, 0, QPF, 0)), paths


def spoil(name):
    w, paths = window(0 if name == 'a row of mode 7 behind the change to 0' else 7)
    w = copy.deepcopy(w)
    row = lambda i: (1000 + i) * f.Meter.ROW  # noqa: E731
    gpu = [i for i, r in enumerate(w['timeline']) if r[0] & 255 < 2]
    if name == "one frame's stamp again in the next":
        a, b = gpu[30], gpu[33]
        w['timeline'][b] = w['timeline'][b][:4] + w['timeline'][a][4:]
    elif name == 'a list that was cancelled: no stamps':
        w['timeline'][gpu[20]] = w['timeline'][gpu[20]][:4] + (0, 0)
    elif name == 'a row of mode 7 behind the change to 0':
        w['rows'][row(1) + 3] = 700
    elif name == 'a row that was not written':
        w['rows'][row(9) + 8] = w['rows'][row(9) + 9] = 0
    elif name == 'a row left out between two frames':
        for i in range(20, N + 1):
            w['rows'][row(i)] += 1
    elif name == 'a frame nobody presented for the queues':
        w['timeline'] = [r for i, r in enumerate(w['timeline']) if not (r[0] == 2 and i == 40)]
    elif name == 'a present the queues have twice':
        k = [i for i, r in enumerate(w['timeline']) if r[0] == 2][15]
        r = w['timeline'][k]
        w['timeline'].insert(k + 1, (r[0], r[1], r[2] + 50, r[3], 0, 0))
    elif name == 'a path that is not known':
        del paths[w['records'][12]['present']]
    elif name == 'a path half unknown':
        paths[w['records'][12]['present']] = (10.0, 12.0, 125.0)
    elif name == 'mode 7 with nothing of its own':
        for i in range(N + 1):
            w['rows'][row(i) + 3:row(i) + 8] = [0] * 5
    elif name == 'a frame of 300 ms':
        for r in w['records'][30:]:
            r['present'] += 269 * QPF // 1000
        late = {i: r for i, r in enumerate(w['timeline'])}
        k = [i for i, r in late.items() if r[0] == 2][30]
        w['timeline'] = [r if i < k else (r[0], r[1], r[2] + 269 * QPF // 1000, r[3], r[4], r[5]) for i, r in late.items()]
        for i in range(30, N + 1):
            c = (w['rows'][row(i) + 8] | w['rows'][row(i) + 9] << 32) + 269 * QPF // 1000
            w['rows'][row(i) + 8], w['rows'][row(i) + 9] = c & 0xFFFFFFFF, c >> 32
        paths.update({r['present']: (21.5, 0.0, 125.0) for r in w['records'][30:]})
    return w, paths


SPOILT = ["one frame's stamp again in the next", 'a list that was cancelled: no stamps', 'a row of mode 7 behind the change to 0', 'a row that was not written', 'a row left out between two frames',
          'a frame nobody presented for the queues', 'a present the queues have twice', 'a path that is not known', 'a path half unknown', 'mode 7 with nothing of its own', 'a frame of 300 ms']


def before_a_window():
    """What ends a window before it begins, or the series before its first launch: (name, refused how or None)."""
    class Still(f.Meter):
        def __init__(self, counts, gpu):
            self.g, self.first, self.counts, self.at, self.gpu = None, True, counts, 0, gpu

        def count(self):
            self.at += self.counts
            return self.at

    def tried(name, do, kind):
        try:
            do()
            return name, None
        except kind as e:
            return name, str(e)
    yield tried('a counter of frames that stands still', lambda: Still(0, None).wait(100, .2), f.Invalid)
    records, timeout = f.hitch_bench.profile_records, f.RULES['steady_timeout_s']
    try:
        f.RULES['steady_timeout_s'] = .5
        for name, slope in (('a game that has not come to rest', .0005), ('one that has', .00001)):
            f.hitch_bench.profile_records = lambda g, a, b: [dict(gpu=29 * (1 + slope * i), interval=31.) for i in range(b - a)]  # noqa: B023
            r = tried(name, Still(400, None).steady, f.Invalid)
            yield (r[0], r[1]) if slope > .0001 else (r[0], 'taken, as it has to be' if r[1] is None else None)
    finally:
        f.hitch_bench.profile_records, f.RULES['steady_timeout_s'] = records, timeout
    import run_acceptance as acceptance
    out = f.OUT
    with tempfile.TemporaryDirectory(prefix='vg-plan-') as folder:
        f.OUT = Path(folder)
        (f.OUT / 'profiles').mkdir()
        for n in f.PROFILES:
            (f.OUT / f'profiles/mode{n}.json').write_text('{}' + n)
        good = dict(dllSha256=f.sha(f.installed()), exeSha256=f.sha(acceptance.EXE_PATH), simSha256=f.sha(f.session.SIM_DLL), profiles={n: f.sha(f.OUT / f'profiles/mode{n}.json') for n in f.PROFILES})

        def write(doc):
            (f.OUT / 'plan.json').write_text(json.dumps(doc))
            (f.OUT / 'plan.sha256').write_text(f.sha(f.OUT / 'plan.json') + '\n')
        try:
            write(good)
            f.check_plan()
            yield 'the plan as it was frozen', 'taken, as it has to be'
            for name, key in (('another plugin', 'dllSha256'), ('another game', 'exeSha256'), ('another simulator', 'simSha256')):
                write(dict(good, **{key: '0' * 64}))
                yield tried(name, f.check_plan, SystemExit)
            write(good)
            (f.OUT / 'profiles/mode7.json').write_text('{"changed": 1}')
            yield tried('another profile', f.check_plan, SystemExit)
            (f.OUT / 'plan.json').write_text(json.dumps(dict(good, frames=100)))
            yield tried('another plan', f.check_plan, SystemExit)
        finally:
            f.OUT = out


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--out')
    a = p.parse_args()
    said, failed = [], 0
    for mode in (0, 7):
        w, paths = window(mode)
        t = f.assemble(w, paths, QPF, N)
        # 6..33 ms: 27 of it from first to last, 14 + 9 busy: what runs beside other work counts once
        right = len(t) == N and all(r[0] == r[1] == 1001 + i and r[-5:] == [21500, 125000, 27000, 23000, 31000] for i, r in enumerate(t))
        failed += not right
        said.append(f'{"ok" if right else "FAILED":8} mode {mode}, as it is: {len(t)} frames, each as it was made: critical 21.5 ms, work 125, from first to last 27, busy 23, interval 31')
    for name in SPOILT:
        w, paths = spoil(name)
        try:
            f.assemble(w, paths, QPF, N)
            failed += 1
            said.append(f'TAKEN    {name}')
        except f.Invalid as e:
            said.append(f'ok       {name}: {e}')
    for name, how in before_a_window():
        failed += how is None
        said.append(f'{"TAKEN" if how is None else "ok":8} {name}: {how}')
    said.append('the reader takes the windows that are whole and none of the others' if not failed else f'{failed} FAILED')
    print(*said, sep='\n')
    if a.out:
        open(a.out, 'w', encoding='utf-8', newline='\n').write('\n'.join(said) + '\n')
    sys.exit(1 if failed else 0)


if __name__ == '__main__':
    main()
