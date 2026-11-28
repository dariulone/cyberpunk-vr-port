"""Rust build against Rust build in one game folder: the builds take turns, one owned launch per step.

    py -3.13 -B tools/vr_bench/builds_ab.py --build A=<dir> --build B=<dir> --plan "vr:A,vr:B,vr:B,vr:A"
                                            [--ini KEY=VALUE] [--launcher KEY=VALUE] [--keep B] [--tag x] [--reps 3]

<dir> holds a build's cyberpunkvrport.dll + cyberpunkvrport.pdb (the PDB names the exports vr_bench reads). Steps:
  vr:<build>           vr_bench.py run (its default trajectories)
  hitch:<build>        hitch_bench.py on ManualSave-491 (the default hops, "home" as a teleport to the save's start)
  ab:<build>[:<traj>]  vr_bench.py ab, CyberpunkVR_EngineSinglePass 0 / 1, ABBA x --reps
Each step: the build's pair copied into <game>\\cyberpunkvrport, a throwaway launch (below), vrport.ini with
ab_builds.BENCH_INI (+ --ini), vrport-launcher.ini with --launcher (e.g. custom_res=1 width=768 height=832), the
benchmark simulator (CVR_SIM_DLL's json) as HKLM's OpenXR runtime for that launch only. The installed pair, both ini
files and the runtime go back whatever happens (the original pair kept in build/bench-aside-<stamp>); --keep installs
that build at the end instead. ab_builds.py is the C++ against Rust driver.

The first launch after the DLL changed could come up flat with a loader of 0.2.5 or older (powrprof.dll): the game once
loaded C:\\Windows\\SYSTEM32\\powrprof.dll instead of the port's loader and the port never started (the loader is
XINPUT9_1_0.dll since 0.2.6, which has no such race). So every swap is followed by a throwaway launch until the
loader's trace (log\\loader-trace.txt) shows it ran, and every measured step checks "the port started" in the trace:
a step without it (or a game up 45 s without the loader) is killed and run again once.
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE))
import ab_builds as abb  # noqa: E402

GAME = abb.GAME
PORT = GAME / 'cyberpunkvrport'
INI = PORT / 'config/vrport.ini'
LAUNCHER = PORT / 'config/vrport-launcher.ini'
TRACE = PORT / 'log/loader-trace.txt'
EXE = GAME / 'bin/x64/Cyberpunk2077.exe'
PAIR = ('cyberpunkvrport.dll', 'cyberpunkvrport.pdb')
HOME_TP = 'tp:-1432.07,1265.90,23.09'   # ManualSave-491's start (its metadata)
HOPS = f'none;roof:-1282,1266;roof:-1432,1416;roof:-1582,1266;roof:-1432,1116;{HOME_TP};open;{HOME_TP};none'


def log(text):
    print(f'[builds_ab {time.strftime("%H:%M:%S")}] {text}', flush=True)


def game_pids():
    out = subprocess.run(['tasklist', '/FI', 'IMAGENAME eq Cyberpunk2077.exe', '/FO', 'CSV', '/NH'],
                         capture_output=True, text=True).stdout
    return [int(line.split('","')[1]) for line in out.splitlines() if line.startswith('"Cyberpunk2077.exe"')]


def kill_game():
    for pid in game_pids():
        subprocess.run(['taskkill', '/PID', str(pid), '/F'], capture_output=True)
    for _ in range(60):
        if not game_pids():
            return
        time.sleep(0.5)


def trace_since(t0, needle):
    try:
        return TRACE.stat().st_mtime >= t0 and needle in TRACE.read_text(encoding='utf-8', errors='replace')
    except OSError:
        return False


def install(src):
    for name in PAIR:
        shutil.copy2(src / name, PORT / name)
    with open(PORT / PAIR[0], 'rb') as f:   # read the fresh DLL end to end before the launch (see ab_builds.settle)
        while f.read(1 << 22):
            pass
    time.sleep(3)
    t0 = time.time()
    subprocess.Popen([str(EXE), '-skipStartScreen'], cwd=EXE.parent)
    while time.time() - t0 < 40 and not trace_since(t0, 'WinMain: loading the port'):
        time.sleep(0.5)
    ran = trace_since(t0, 'WinMain: loading the port')
    log(f'warm launch: the port loader {"ran" if ran else "did NOT run"} ({time.time() - t0:.0f} s)')
    kill_game()
    time.sleep(3)


def newest(pattern):
    runs = sorted((ROOT / 'build/vr-bench').glob(pattern))
    return str(runs[-1]) if runs else None


def step_command(kind, label, extra, reps):
    py = [sys.executable, '-B']
    if kind == 'vr':
        return py + [str(HERE / 'vr_bench.py'), 'run', '--label', label, '--any-dll', '--no-telegram'], f'*-{label}'
    if kind == 'hitch':
        return py + [str(HERE / 'hitch_bench.py'), '--label', label, '--save', 'ManualSave-491', '--hops', HOPS,
                     '--export', 'CyberpunkVR_ArchiveReadPoolCounts[2]', '--any-dll', '--no-telegram'], \
            f'*-hitch-{label}'
    if kind == 'ab':
        return py + [str(HERE / 'vr_bench.py'), 'ab', '--label', label, '--variant', 'CyberpunkVR_EngineSinglePass=0',
                     '--variant', 'CyberpunkVR_EngineSinglePass=1', '--labels', 'off,on', '--traj', extra or 'still',
                     '--reps', str(reps), '--any-dll', '--no-telegram'], f'*-ab-{label}'
    raise SystemExit(f'unknown step kind {kind}')


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--build', action='append', required=True, help='NAME=<dir with the DLL and its PDB>')
    p.add_argument('--plan', required=True, help='steps, e.g. "vr:A,vr:B,vr:B,vr:A,ab:B:yaw_fast,hitch:A"')
    p.add_argument('--ini', action='append', default=[], help='KEY=VALUE over the benchmark vrport.ini keys')
    p.add_argument('--launcher', action='append', default=[], help='KEY=VALUE over vrport-launcher.ini for the run')
    p.add_argument('--keep', default='', help='the build left installed (default: the pair found installed)')
    p.add_argument('--tag', default='ab')
    p.add_argument('--reps', type=int, default=3)
    a = p.parse_args()
    builds = {k: Path(v) for k, v in (b.split('=', 1) for b in a.build)}
    for k, d in builds.items():
        for name in PAIR:
            if not (d / name).exists():
                sys.exit(f'{k}: {d / name} missing')
    if a.keep and a.keep not in builds:
        sys.exit(f'--keep {a.keep}: no such build')
    if abb.game_running():
        sys.exit('close the game first')
    if b'head_trajectory' not in abb.SIM_DLL.read_bytes():
        sys.exit(f'{abb.SIM_DLL}: not the head_trajectory simulator build (CVR_SIM_DLL)')
    stamp = time.strftime('%Y%m%d-%H%M%S')
    aside = ROOT / f'build/bench-aside-{stamp}'
    aside.mkdir(parents=True)
    for name in PAIR:
        shutil.copy2(PORT / name, aside / name)
    ini_original = INI.read_bytes()
    launcher_original = LAUNCHER.read_bytes()
    (aside / 'vrport.ini').write_bytes(ini_original)
    (aside / 'vrport-launcher.ini').write_bytes(launcher_original)
    previous_runtime = abb.active_runtime()
    (aside / 'runtime.txt').write_text(previous_runtime, encoding='utf-8')
    log(f'aside {aside}; runtime {previous_runtime}')
    results = []
    try:
        keys = dict(abb.BENCH_INI, **dict(kv.split('=', 1) for kv in a.ini))
        INI.write_bytes(abb.ini_with(ini_original.decode('utf-8', errors='replace'), keys).encode('utf-8'))
        log('vrport.ini: ' + ', '.join(f'{k}={v}' for k, v in keys.items()))
        if a.launcher:
            lkeys = dict(kv.split('=', 1) for kv in a.launcher)
            LAUNCHER.write_bytes(abb.ini_with(launcher_original.decode('utf-8', errors='replace'), lkeys)
                                 .encode('utf-8'))
            log('vrport-launcher.ini: ' + ', '.join(f'{k}={v}' for k, v in lkeys.items()))
        env = dict(os.environ, CVR_SIM_DLL=str(abb.SIM_DLL), CVR_PORT_DIR=str(PORT))
        for i, step in enumerate(s.strip() for s in a.plan.split(',') if s.strip()):
            kind, _, rest = step.partition(':')
            build, _, extra = rest.partition(':')
            if build not in builds:
                raise SystemExit(f'step {step}: no build {build}')
            label = f'{a.tag}{i}-{kind}-{build}'
            cmd, pattern = step_command(kind, label, extra, a.reps)
            install(builds[build])
            for attempt in range(2):
                abb.set_runtime(abb.SIM_JSON)
                log(f'step {i} {step} (attempt {attempt + 1}): runtime {abb.active_runtime()}; ' + ' '.join(cmd[2:]))
                t0 = time.time()
                proc = subprocess.Popen(cmd, cwd=ROOT, env=env)
                flat = False
                while proc.poll() is None:
                    time.sleep(1)
                    if (not flat and time.time() - t0 > 45 and game_pids()
                            and not trace_since(t0, 'WinMain: loading the port')):
                        flat = True
                        log('  the game came up without the port (flat): closing it')
                        kill_game()
                code = proc.returncode
                abb.set_runtime(previous_runtime)
                started = trace_since(t0, 'the port started')
                if started and not flat:
                    break
                log(f'step {i} {step}: the port did not start (exit {code})' + ('; again' if attempt == 0 else ''))
                kill_game()
                if attempt == 0:
                    install(builds[build])
            results.append(dict(step=step, build=build, label=label, code=code, port=started, out=newest(pattern),
                                minutes=round((time.time() - t0) / 60, 1)))
            log(f'step {i} {step}: exit {code} in {results[-1]["minutes"]} min -> {results[-1]["out"]}')
            (aside / 'results.json').write_text(json.dumps(results, indent=1), encoding='utf-8')
            if abb.game_running():
                raise RuntimeError('the game is still running after the step')
    finally:
        if abb.game_running():
            kill_game()
        abb.set_runtime(previous_runtime)
        INI.write_bytes(ini_original)
        LAUNCHER.write_bytes(launcher_original)
        if a.keep:
            install(builds[a.keep])
        else:
            for name in PAIR:
                shutil.copy2(aside / name, PORT / name)
        log(f'restored: runtime {abb.active_runtime()}, vrport.ini, vrport-launcher.ini, '
            f'installed {a.keep or "the original pair"}')
    print(json.dumps(results, indent=1))


if __name__ == '__main__':
    main()
