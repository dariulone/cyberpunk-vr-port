"""Modes 2 to 5 (one object class with index lists of the port's own) in the running game: owned_modes.py --out FOLDER.

session.py launch first. For every way a window of frames that follow each other, as the port counts them itself
(vg_trace), its totals, and the controls: a triangle changed in mode 2's copy, mode 3's own draw left out, ForceFallback
between two windows of mode 3, mode 4 with nothing culled. The files another run has left in log/vg_trace and cache/vg are
set aside first and put back whatever happens. Pictures: compare_views.py --base Mode=0 --test Mode=3 --freeze."""
import argparse
import json
import shutil
import sys
import time

import session  # noqa: F401  (puts vr_bench and the rest on the path)
import run_acceptance as acc

ASIDE = [acc.VG_TRACE_DIR, acc.VG_CACHE_DIR, acc.VG_MAPPING_FILE]


def aside(path):
    return path.with_name(path.name + '.owned-modes-kept')


def keep():
    for p in ASIDE:
        if aside(p).exists():
            raise SystemExit(f'{aside(p)} is there: a run that did not put it back; rename it yourself')
    for p in ASIDE:
        if p == acc.VG_TRACE_DIR and p.is_dir():
            p.rename(aside(p))  # hundreds of megabytes: moved, not copied
            for name in ('frames', 'events'):
                (p / name).mkdir(parents=True)
        elif p.is_dir():
            shutil.copytree(p, aside(p))
        elif p.exists():
            shutil.copy2(p, aside(p))


def restore():
    for p in ASIDE:
        if aside(p).exists():
            if p.is_dir():
                shutil.rmtree(p)
            elif p.exists():
                p.unlink()
            aside(p).rename(p)


def window(g, case, a, **more):
    """The longest row of frames in the trace as it is: nothing is left out for what it says."""
    f = acc.record_case_window(g, case, 0, a.compat, target_frames=a.frames, **more)
    rows = [json.loads(x) for x in f.read_text(encoding='utf-8-sig', errors='replace').splitlines() if x.startswith('{')] if f.exists() else []
    best, run = [], []
    for r in rows:
        run = run + [r] if run and r['frame'] == run[-1]['frame'] + 1 and r['runId'] == run[-1]['runId'] else [r]
        best = run if len(run) > len(best) else best
    keys = [k for k in (best[0] if best else {}) if isinstance(best[0][k], int) and not isinstance(best[0][k], bool) and k not in ('frame', 'mode', 'requestedBackend', 'executedBackend')]
    total = {k: sum(r[k] for r in best) for k in keys}
    said = dict(case=case, rows=len(rows), frames=len(best), first=best[0]['frame'] if best else None, last=best[-1]['frame'] if best else None, runId=best[0]['runId'] if best else None, **total)
    with open(a.out / 'windows.jsonl', 'a', encoding='utf-8') as out:
        out.write(json.dumps(dict(said, asked={k: v for k, v in more.items()})) + '\n')
    (a.out / f'{case}.jsonl').write_text('\n'.join(json.dumps(r) for r in best) + '\n', encoding='utf-8')
    print(json.dumps(said), flush=True)
    return said


def cycle(g, a):
    """One row of frames, none left out, while the owner changes: stock, mode 3, refused, mode 3, stock. Every range of
    every frame has one owner."""
    f = acc.VG_TRACE_DIR / 'frames/exact.jsonl'
    for n, v in (('CompatFlags', a.compat), ('TraceCase', acc.CASE_INDEX['exact']), ('TraceScene', 0), ('ForceFallback', 0), ('Mode', 3)):
        g.set32('CyberpunkVR_VirtualGeometry' + n, v)
    time.sleep(12)  # the meshes
    g.set32('CyberpunkVR_VirtualGeometryMode', 0)
    time.sleep(2)
    f.unlink(missing_ok=True)
    g.set32('CyberpunkVR_VirtualGeometryTraceActive', 1)
    for n, v in ((None, 0), ('Mode', 3), ('ForceFallback', 1), ('ForceFallback', 0), ('Mode', 0)):
        if n:
            g.set32('CyberpunkVR_VirtualGeometry' + n, v)
        time.sleep(1.5)
    g.set32('CyberpunkVR_VirtualGeometryTraceActive', 0)
    time.sleep(1)
    rows = [json.loads(x) for x in f.read_text(encoding='utf-8-sig').splitlines() if x.startswith('{')]
    (a.out / 'cycle.jsonl').write_text('\n'.join(json.dumps(r) for r in rows) + '\n', encoding='utf-8')
    phases = []
    for r in rows:
        owner = 'VG' if r['executed'] + r['empty'] and not r['stock'] else 'stock' if r['stock'] and not r['executed'] + r['empty'] else 'BOTH' if r['stock'] else 'none'
        key = (r['mode'], r['forceFallback'], owner)
        if not phases or phases[-1][0] != key:
            phases.append([key, 0])
        phases[-1][1] += 1
    gaps = sum(y['frame'] != x['frame'] + 1 for x, y in zip(rows, rows[1:]))
    split = sum(r['eligible'] != r['stock'] + r['executed'] + r['empty'] for r in rows)
    bad = sum(r['wrongOwner'] + r['lostEvents'] for r in rows)
    print(json.dumps(dict(frames=len(rows), gaps=gaps, ranges_without_or_with_two_owners=split, wrong=bad, phases=[[*k, n] for k, n in phases])))


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--out', type=session.Path, required=True)
    p.add_argument('--frames', type=int, default=150)
    p.add_argument('--compat', type=int, default=1, help='1: every opaque static mesh, not the one object alone')
    p.add_argument('--cycle', action='store_true', help='instead: one row of frames over stock, mode 3, refused, mode 3, stock')
    p.add_argument('--unpublished', action='store_true', help='instead: mode 3 in a game just started, first with what is built not published')
    p.add_argument('--cases', default='stock,observe,replay,exact,force,restored,cull,lod')
    a = p.parse_args()
    a.out.mkdir(parents=True, exist_ok=True)
    g = session.game()
    keep()
    try:
        if a.cycle:
            cycle(g, a)
        if a.unpublished:
            g.set32('CyberpunkVR_VirtualGeometryDebugSuppress', 4)
            # (record_case_window sets the switch back: the trace is taken here)
            for n, v in (('CompatFlags', a.compat), ('TraceCase', acc.CASE_INDEX['exact']), ('TraceScene', 0), ('Mode', 3)):
                g.set32('CyberpunkVR_VirtualGeometry' + n, v)
            f = acc.VG_TRACE_DIR / 'frames/exact.jsonl'
            for name, bits in (('unpublished', 4), ('published', 0)):
                g.set32('CyberpunkVR_VirtualGeometryDebugSuppress', bits)
                time.sleep(15)
                f.unlink(missing_ok=True)
                g.set32('CyberpunkVR_VirtualGeometryTraceActive', 1)
                time.sleep(5)
                g.set32('CyberpunkVR_VirtualGeometryTraceActive', 0)
                time.sleep(1)
                rows = [json.loads(x) for x in f.read_text(encoding='utf-8-sig').splitlines() if x.startswith('{')]
                (a.out / f'{name}.jsonl').write_text('\n'.join(json.dumps(r) for r in rows) + '\n', encoding='utf-8')
                print(json.dumps(dict(case=name, frames=len(rows), **{k: sum(r[k] for r in rows) for k in ('eligible', 'stock', 'recorded', 'executed', 'wrongOwner', 'lostEvents')}, resident=acc.read_vg_report(g).get('residentMeshes', 0))), flush=True)
        for case in a.cases.split(',') if not (a.cycle or a.unpublished) else ():
            window(g, case, a, force_fallback=int(case == 'force'), warmup_s=12.0 if case == 'observe' else 3.0, error_px_x100=120 if case == 'lod' else 50)
            (a.out / f'report-{case}.json').write_text(json.dumps(acc.read_vg_report(g), indent=1), encoding='utf-8')
            if case == 'replay':
                g.set32('CyberpunkVR_VirtualGeometryDebugReplayMutate', 1)
                time.sleep(3)
                (a.out / 'report-replay-one-triangle.json').write_text(json.dumps(acc.read_vg_report(g), indent=1), encoding='utf-8')
                g.set32('CyberpunkVR_VirtualGeometryDebugReplayMutate', 0)
    finally:
        acc.reset_vg_controls(g)
        g.set32('CyberpunkVR_VirtualGeometryCompatFlags', 0)
        time.sleep(1)
        restore()


if __name__ == '__main__':
    sys.exit(main())
