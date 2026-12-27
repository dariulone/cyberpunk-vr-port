"""One owned Cyberpunk 2077 VR session kept open between commands (QuickBoot + OpenXR Simulator).

  session.py launch [--save AutoSave-4]     start, wait for gameplay, leave running
  session.py close                          close the owned game, restore the simulator
  session.py set Name=Value ...             write 32-bit exports (CyberpunkVR_ prefix optional)
  session.py get Name ...                   read 32-bit exports
  session.py shot NAME [--yaw --pitch --x --y --z]   stereo capture (L / R / SBS)
  session.py lod [--seconds 2]              the LOD path's counters over an interval, per frame
  session.py ledger [--seconds 2]           what became of the decisions, from the batch to the GPU's fence
  session.py stages                         instances by frame and stage: a snapshot that changes mid-frame shows
  session.py gpu [--frames 240] [--seconds 2]        GPU / CPU frame ring medians
"""
import argparse
import ctypes
import json
import os
import re
from pathlib import Path
import shutil
import statistics
import struct
import sys
import time

ROOT = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / p) for p in ('tools/virtual_geometry', 'tools/vr_bench', 'tools/sim_harness',
                                        'tools/single_pass_tests', 'tools/quickboot_tests', 'tools/roomscale_tests',
                                        'tools/swimming_tests')]
import vr_bench  # noqa: E402

OUT = ROOT / 'build/vg-session'
STATE = OUT / 'state.json'
RUNTIME = Path(os.environ['LOCALAPPDATA']) / 'openxr/1/active_runtime.json'
SIM_DLL = Path(r'C:\Users\lone33\Desktop\OpenXR-Simulator-harness\openxr_simulator.dll')


def pid():
    return json.loads(STATE.read_text(encoding='utf-8'))['pid']


def again(make, tries=5):
    """A snapshot of a process' modules fails now and then while it loads one: not a dead game."""
    for i in range(tries):
        try:
            return make()
        except (OSError, ctypes.ArgumentError):
            if i == tries - 1 or not vr_bench.game_running():
                raise
            time.sleep(.5)


def game():
    return again(lambda: vr_bench.Game(pid(), symbols=vr_bench.SYMBOLS + ['CyberpunkVR_SinglePass', 'CyberpunkVR_EngineSinglePass', 'CyberpunkVR_GpuFrameRing', 'CyberpunkVR_GpuFrameCount', 'CyberpunkVR_GameThreadIdle*', 'CyberpunkVR_SceneVelocity*', 'CyberpunkVR_SceneObjectVelocity', 'CyberpunkVR_KnownMonitors*']))


def sim():
    from simxr import Sim
    return again(lambda: Sim(pid=pid(), focus_away=True))


def full(name):
    return name if name.startswith('CyberpunkVR_') else 'CyberpunkVR_' + name


SAVES = Path.home() / 'Saved Games/CD Projekt Red/Cyberpunk 2077'
KEPT = OUT / 'kept-saves'


def saves(what):
    """The game saves by itself while it is tested, over the oldest of the player's automatic saves. 'keep' copies those
    before a launch, 'restore' puts them back once the game is closed; what the test wrote is moved to test-saves."""
    if what == 'keep':
        if KEPT.exists():
            return  # a session that was never closed properly: what it kept is what the player had
        shutil.copytree(SAVES, KEPT.with_suffix('.part'), ignore=lambda d, names: [n for n in names if Path(d) == SAVES and not n.startswith('AutoSave-') and n != 'user.gls'])
        KEPT.with_suffix('.part').rename(KEPT)
        return
    if not KEPT.exists() or vr_bench.game_running():
        return
    same = lambda a, b: a.exists() and {f.name: (f.stat().st_size, int(f.stat().st_mtime)) for f in a.iterdir()} == {f.name: (f.stat().st_size, int(f.stat().st_mtime)) for f in b.iterdir()}  # noqa: E731
    for d in SAVES.glob('AutoSave-*'):
        if not same(KEPT / d.name, d):
            target = OUT / 'test-saves' / f'{int(time.time())}-{d.name}'
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.move(d, target)
    for d in KEPT.glob('AutoSave-*'):
        if not (SAVES / d.name).exists():
            shutil.copytree(d, SAVES / d.name)
    if (KEPT / 'user.gls').exists():
        shutil.copy2(KEPT / 'user.gls', SAVES / 'user.gls')
    shutil.rmtree(KEPT)


LAUNCHER = vr_bench.INI.with_name('vrport-launcher.ini')
LAUNCHER_WAS = OUT / 'launcher-was.ini'
# What every measurement is made at. VG_EYE=640x640 before `launch`: so small that the processor is what a frame waits for.
EYE = tuple(int(v) for v in os.environ.get('VG_EYE', '2080x2104').split('x'))


def eye_size():
    """The resolution an eye was given in the launcher's file."""
    v = dict(x.split('=', 1) for x in LAUNCHER.read_text(encoding='utf-8-sig').split() if '=' in x)
    return int(v['width']), int(v['height'])


def launcher(what):
    """The launcher shows its window at every start and writes down what stands in it. On 2026-12-24 between 10:09 and 10:27 the
    size went from 2080x2104 to the next one of its list, 2328x2352; by what is not known. 'keep' puts the player's file aside
    and asks for EYE, 'restore' puts it back as it was."""
    if what == 'keep':
        if not LAUNCHER_WAS.exists():
            LAUNCHER_WAS.write_bytes(LAUNCHER.read_bytes())
        import re
        b = LAUNCHER_WAS.read_bytes()
        for name, v in zip((b'width', b'height'), EYE):
            b = re.sub(rb'(?m)^' + name + rb'=\d+', name + b'=%d' % v, b)
        if 'VG_EYE' in os.environ:  # (one that is not in the launcher's list)
            b = re.sub(rb'(?m)^custom_res=\d+', b'custom_res=1', b)
        LAUNCHER.write_bytes(b)
    elif LAUNCHER_WAS.exists() and not vr_bench.game_running():
        LAUNCHER.write_bytes(LAUNCHER_WAS.read_bytes())
        LAUNCHER_WAS.unlink()


def launch(save):
    import run_acceptance as acceptance
    panel_back()
    if vr_bench.game_running():
        raise SystemExit('Cyberpunk2077.exe is already running')
    OUT.mkdir(parents=True, exist_ok=True)
    saves('keep')
    launcher('keep')
    if RUNTIME.exists() and SIM_DLL.parent.name not in RUNTIME.read_text(encoding='utf-8'):
        RUNTIME_WAS.write_bytes(RUNTIME.read_bytes())
    acceptance.register_simulator(SIM_DLL)
    vr_bench.live('launch', STATE, '--timeout', '300', '--simulator', str(SIM_DLL), '--save', save, timeout=420)
    if json.loads(STATE.read_text(encoding='utf-8')).get('startup', {}).get('awaitingContinue'):
        vr_bench.live('continue', STATE, '--timeout', '90', timeout=150)
    try:
        game().set32('CyberpunkVR_VirtualGeometryFlight', 1)  # a lost device names its draw: log/vg_flight.txt
    except (KeyError, RuntimeError, SystemExit):
        print('a port without virtual geometry')
    if eye_size() != EYE:
        close()
        raise SystemExit(f'another resolution was picked in the launcher while the game started: {eye_size()}')
    print('pid', pid())


def close():
    panel_back()
    try:
        s = sim()
        s.head()
        s.restore()
    except Exception as e:  # the game may be gone already, and with it the hands' poses
        print('the simulator\'s hands are not as they were:', e)
    if RUNTIME_WAS.exists():  # the OpenXR runtime that was active before `launch`
        RUNTIME.write_bytes(RUNTIME_WAS.read_bytes())
        RUNTIME_WAS.unlink()
    try:
        vr_bench.live('close', STATE, timeout=120)
    finally:
        saves('restore')
        launcher('restore')


def rings(g, frames=240, settle=2.0):
    time.sleep(settle)
    c0, g0 = g.ring_counts()
    end = time.monotonic() + 40
    while time.monotonic() < end:
        time.sleep(.1)
        c1, g1 = g.ring_counts()
        if g1 - g0 >= frames:
            break
    gpu = g.ring('CyberpunkVR_FrameRingGpu', g0, g1)
    cpu = g.ring('CyberpunkVR_FrameRingCpu', c0, c1)
    med = lambda v: round(statistics.median(v), 3) if v else None  # noqa: E731
    return dict(gpu=med(gpu), cpu=med(cpu), gpuFrames=len(gpu), cpuFrames=len(cpu))


LOD = ('frames batches instances source_tris drawn_tris reduced draws missed waiting checked inconsistent entries ready nothing '
       'pool_bytes readback_bytes build_us build_tris queued evicted rejected begins late focal_x100 outside hidden boxes boxes_out read_again read_differs boxes_persistent '
       'mcycles_persistent mcycles_frame mcycles_skinned mcycles_draws '
       'by_plain by_normal by_garment by_dents by_pieces by_moved by_unknown').split()
PER_FRAME = set('batches instances source_tris drawn_tris reduced draws missed waiting checked inconsistent begins late outside hidden boxes boxes_out boxes_persistent mcycles_persistent mcycles_frame mcycles_skinned mcycles_draws'.split() + LOD[-7:])


def lod_stats(g):
    return {n: g.u64('CyberpunkVR_VirtualGeometryLodStats', i) / (1e6 if n.startswith('mcycles') else 1) for i, n in enumerate(LOD)}


def lod(g, seconds=2.0):
    check = g.u32('CyberpunkVR_VirtualGeometryLodCheck')
    if not check & 2:  # the chunks nothing is drawn for count too, except while the time is measured
        g.set32('CyberpunkVR_VirtualGeometryLodCheck', check | 4)
        time.sleep(.2)
    a = lod_stats(g)
    time.sleep(seconds)
    b = lod_stats(g)
    g.set32('CyberpunkVR_VirtualGeometryLodCheck', check)
    frames = b['frames'] - a['frames']
    # (no frame of the path: nothing can be said of one)
    r = {n: (round((b[n] - a[n]) / frames, 2) if frames > 0 else None) if n in PER_FRAME else b[n] for n in LOD}
    r['frames'] = frames
    r['kept'] = round(r['drawn_tris'] / r['source_tris'], 4) if r['source_tris'] else None
    return r


LEDGER_HEAD = ('version words sequence device scene epoch mode frame completed_frame lists flying unknown resubmitted presents '
               'given_unknown less_others').split()
LEDGER_ROWS = 'requested planned accepted refused recorded submitted completed discarded'.split()


def ledger(g):
    """The versioned export (rust/crates/cvr-render/src/virtual_geometry/lod/ledger.rs), one consistent state of it."""
    at = g.addr('CyberpunkVR_VirtualGeometryLodLedger')
    for _ in range(200):
        n = struct.unpack('<52Q', g.read(at, 52 * 8))
        again = struct.unpack('<Q', g.read(at + 16, 8))[0]
        if n[2] % 2 == 0 and n[2] == again:
            break
        time.sleep(.001)
    else:
        raise RuntimeError('the ledger never stood still')
    if (n[0], n[1]) != (1, 52):
        raise RuntimeError(f'ledger version {n[0]}, {n[1]} words')
    r = dict(zip(LEDGER_HEAD, n))
    given = r.pop('given_unknown'), r.pop('less_others')
    r['pipelines'] = dict(given=given[0] >> 32, unknown=given[0] & 0xFFFFFFFF, less=given[1] >> 32, others=given[1] & 0xFFFFFFFF)
    r['rows'] = {name: dict(zip(('calls', 'instances', 'source', 'drawn'), n[16 + 4 * i:])) for i, name in enumerate(LEDGER_ROWS)}
    r['contracts'] = dict(zip(('stock', 'hide', 'levels', 'mixed'), n[48:]))
    return r


def ledger_frames(g, seconds=2.0):
    """The ledger's rows a frame over an interval; all of one epoch."""
    a = ledger(g)
    time.sleep(seconds)
    b = ledger(g)
    if a['epoch'] != b['epoch']:
        raise RuntimeError('the mode was switched meanwhile')
    frames = b['frame'] - a['frame']
    if frames <= 0:
        raise RuntimeError('no frame between the two')
    out = {k: b[k] for k in ('device', 'scene', 'epoch', 'mode', 'frame', 'completed_frame', 'lists', 'flying', 'unknown', 'resubmitted', 'pipelines')}
    out['frames'] = b['frame'] - a['frame']
    out['rows'] = {n: {k: round((b['rows'][n][k] - v) / frames, 1) for k, v in row.items()} for n, row in a['rows'].items()}
    out['contracts'] = {k: round((b['contracts'][k] - v) / frames, 1) for k, v in a['contracts'].items()}
    return out


GROUPS = ('spans packets groups draws groups_drawn draws_drawn given_back waiting submitted over failed_list failed_signal '
          'no_room no_pipeline refused not_drawn gpu_commands gpu_stale gpu_instances_low gpu_instances_high gpu_triangles_low gpu_triangles_high gpu_groups _ '
          'slots slots_held commands_taken counts_taken lists flying slots_written submissions backups backup_draws').split()
GROUPS_NOW = GROUPS[24:30]
WHYS = 'packets grouped parameters own contract chunk short waiting room'.split()


def cuts(g, seconds=2.0):
    """What the GPU's walks through the chunks' trees came to (groups/gpu.rs CUTS), a frame."""
    def read():
        v = [g.u64('CyberpunkVR_VirtualGeometryGroupCuts', i) for i in range(16)]
        return g.u64('CyberpunkVR_PresentTiming', 0), v
    (fa, a), _ = read(), time.sleep(seconds)
    fb, b = read()
    n = fb - fa
    if n <= 0:
        raise RuntimeError('no frame between the two')
    d = [(y - x) % (1 << 32) / n for x, y in zip(a, b)]
    wide = lambda i: ((b[i] | b[i + 1] << 32) - (a[i] | a[i + 1] << 32)) / n
    return dict(frames=n, walks=d[0], nodes=d[1], nodes_out_of_view=d[2], clusters=d[3], clusters_out_of_view=d[4], clusters_turned_away=d[5], clusters_hidden=d[6], clusters_coarser=d[7],
                clusters_one_eye=d[8], no_room=d[9], triangles=wide(10), triangles_left=wide(12), clusters_left=d[14],
                # the four answers of the two eyes to a cluster: neither, the left one alone, the right one alone, both
                clusters_no_eye=d[4] + d[5] + d[6], clusters_left_eye=d[15], clusters_right_eye=d[8] - d[15], clusters_both_eyes=d[14] - d[8])


def groups(g, seconds=2.0):
    """Mode 7's counters (rust/crates/cvr-render/src/virtual_geometry/groups/mod.rs), a frame; those of GROUPS_NOW as they are."""
    def read():
        r = {n: g.u64('CyberpunkVR_VirtualGeometryGroupStats', i) for i, n in enumerate(GROUPS) if n != '_'}
        for n in ('gpu_instances', 'gpu_triangles'):
            r[n] = r.pop(n + '_low') | r.pop(n + '_high') << 32
        r['frame'] = g.u64('CyberpunkVR_PresentTiming', 0)
        return r

    def whys():
        n = len(WHYS)
        all_ = struct.unpack(f'<{64 * n}Q', g.read(g.addr('CyberpunkVR_VirtualGeometryGroupWhy'), 64 * n * 8))
        return [all_[s * n:s * n + n] for s in range(64)]
    a, rows = read(), whys()
    time.sleep(seconds)
    b = read()
    frames = b['frame'] - a['frame']
    if frames <= 0:
        raise RuntimeError('no frame between the two')
    why = [[y - x for x, y in zip(*r)] for r in zip(rows, whys())]
    print('stage  ' + ' '.join(f'{n:>10}' for n in WHYS))
    for stage, r in enumerate(why):
        if r[0]:
            print(f'{stage:5}  ' + ' '.join(f'{v / frames:10.1f}' for v in r))
    return {'frames': frames, **{n: b[n] if n in GROUPS_NOW else round((v - a[n]) % (1 << 32 if n.startswith('gpu') else 1 << 64) / frames, 1) for n, v in b.items() if n != 'frame'}}


def stages(g, frames=40):
    """Every stage's instance count over the last frames of a checked run: smallest, median, largest."""
    g.set32('CyberpunkVR_VirtualGeometryLodCheck', 1)
    time.sleep(4)
    raw = g.read(g.addr('CyberpunkVR_VirtualGeometryLodStages'), 64 * 64 * 4)
    g.set32('CyberpunkVR_VirtualGeometryLodCheck', 0)
    n = struct.unpack('<4096I', raw)
    rows = [n[f * 64:f * 64 + 64] for f in range(64)]
    busy = [r for r in rows if sum(r)]
    totals = sorted(sum(r) for r in busy)
    print('frames', len(busy), 'instances a frame: smallest', totals[:3], 'median', totals[len(totals) // 2], 'largest', totals[-3:])
    for s in range(64):
        v = sorted(r[s] for r in busy)
        if v and v[-1]:
            print(f'  stage {s:2}: {v[:3]} {v[len(v) // 2]} {v[-2:]}')


KEEP_SHOTS = 60


def prune_shots():
    """A picture is 7 MB: only the last ones stay; what proves something is copied away by who needs it."""
    if (OUT / 'shots').exists():
        for old in sorted((OUT / 'shots').iterdir(), key=lambda p: p.stat().st_mtime)[:-KEEP_SHOTS]:
            old.unlink(missing_ok=True)


def without_panel():
    """The statistics panel stands before a tenth of the picture and its numbers never stand still: off while pictures
    are compared (the port reads vrport.ini when it is written), and as it was when this process ends, or, when it was
    killed, with the session's next step."""
    import atexit
    panel_back()
    was = PANEL.search(vr_bench.INI.read_bytes())
    if not was or was[2] == b'0':
        return
    PANEL_WAS.write_bytes(was[2])
    atexit.register(panel_back)
    vr_bench.INI.write_bytes(PANEL.sub(rb'\g<1>0', vr_bench.INI.read_bytes()))
    time.sleep(1)


PANEL = re.compile(rb'(?m)^(xr_framegen_overlay=)(\d+)')
PANEL_WAS = OUT / 'panel-was'
FRAMEGEN = re.compile(rb'(?m)^(xr_framegen=)(\d+)')
FRAMEGEN_WAS = OUT / 'framegen-was'
RUNTIME_WAS = OUT / 'runtime-was.json'


def panel_back():
    """The player's own settings, if `without_panel` or `with_framegen` changed them."""
    for key, kept in ((PANEL, PANEL_WAS), (FRAMEGEN, FRAMEGEN_WAS)):
        if kept.exists():
            was = kept.read_bytes()
            vr_bench.INI.write_bytes(key.sub(lambda m: m[1] + was, vr_bench.INI.read_bytes()))  # noqa: B023
            kept.unlink()


def with_framegen():
    """Frame generation on: the port captures motion vectors for it alone. Back as `without_panel`'s."""
    import atexit
    was = FRAMEGEN.search(vr_bench.INI.read_bytes())
    if not was or was[2] != b'0':
        return
    FRAMEGEN_WAS.write_bytes(was[2])
    atexit.register(panel_back)
    vr_bench.INI.write_bytes(FRAMEGEN.sub(rb'\g<1>1', vr_bench.INI.read_bytes()))
    time.sleep(3)


def shot(name, pose, settle=2.0):
    s = sim()
    s.head(**pose)
    time.sleep(settle)
    (OUT / 'shots').mkdir(parents=True, exist_ok=True)
    prune_shots()
    return s.shot(OUT / 'shots' / name, eyes='both', eye_size=0, fmt='png', timeout=30)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('command', choices=('launch', 'close', 'set', 'get', 'shot', 'gpu', 'lod', 'ledger', 'groups', 'stages', 'saves'))
    p.add_argument('items', nargs='*')
    p.add_argument('--save', default='AutoSave-4')
    p.add_argument('--frames', type=int, default=240)
    p.add_argument('--seconds', type=float, default=2.0)
    for axis, default in (('yaw', 0.), ('pitch', 0.), ('x', 0.), ('y', 1.7), ('z', 0.)):
        p.add_argument('--' + axis, type=float, default=default)
    a = p.parse_args()
    if a.command == 'launch':
        launch(a.save)
    elif a.command == 'close':
        close()
    elif a.command == 'set':
        g = game()
        for item in a.items:
            name, value = item.split('=')
            g.set32(full(name), int(value, 0))
    elif a.command == 'get':
        g = game()
        for name in a.items:
            print(name, g.u32(full(name)))
    elif a.command == 'shot':
        print(shot(a.items[0], dict(yaw=a.yaw, pitch=a.pitch, roll=0., pos=(a.x, a.y, a.z)), a.seconds))
    elif a.command == 'saves':
        saves(a.items[0])
    elif a.command == 'stages':
        stages(game())
    elif a.command == 'groups':
        print(json.dumps(groups(game(), a.seconds)))
        print(json.dumps({k: round(v, 1) for k, v in cuts(game(), a.seconds).items()}))
    elif a.command == 'ledger':
        r = ledger_frames(game(), a.seconds)
        rows, contracts = r.pop('rows'), r.pop('contracts')
        print(json.dumps(r))
        for name, row in rows.items():
            print(f'  {name:10}', '  '.join(f'{k} {v:12,.1f}' for k, v in row.items()))
        print('  contracts ', contracts)
    elif a.command == 'lod':
        print(json.dumps(lod(game(), a.seconds)))
    else:
        print(json.dumps(rings(game(), a.frames, a.seconds)))


if __name__ == '__main__':
    main()
