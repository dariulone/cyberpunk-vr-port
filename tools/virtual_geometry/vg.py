"""vg.py -- every step of the virtual geometry's delivery under one name, with the exit code of what it runs.

    py -3.13 -B tools/virtual_geometry/vg.py build               the C++ tools and the plugin
    py -3.13 -B tools/virtual_geometry/vg.py test [--debug]      Rust and C++ tests; --debug: under D3D12's debug layer too
    py -3.13 -B tools/virtual_geometry/vg.py cook FOLDER         the LOD chains of raw meshes, their errors measured again
    py -3.13 -B tools/virtual_geometry/vg.py capture NAME        both eyes of the running game (session.py launch first)
    py -3.13 -B tools/virtual_geometry/vg.py bench SAVE          off, on, on, off in one process, one preset (ab.py)
    py -3.13 -B tools/virtual_geometry/vg.py analyze             the delivery made from the raw files (deliver_v2.py)
    py -3.13 -B tools/virtual_geometry/vg.py verify [FOLDER]     the task's own verify.py: 0 only when all 72 checks pass
    py -3.13 -B tools/virtual_geometry/vg.py rollback [DLL]      the owned game closed, saves, simulator and panel as they
                                                                 were, mode off; DLL: that plugin back in the game

    py -3.13 -B tools/virtual_geometry/vg.py complete [DLL]      what is built is what is committed: no source changed, lost
                                                                 or left out of git; the plugin in the game (and in the
                                                                 running one) is the one that was built, or DLL

What follows -- goes to the program behind the step as it is. Nothing here touches a game it did not start: bench, capture
and rollback go through session.py, which knows its own process."""
import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
TOOLS = ROOT / 'build/vg-tools'
SPEC = ROOT / 'docs/virtual-geometry-v2/docs/virtual-geometry-v2'
M = 'CyberpunkVR_VirtualGeometryMode'


def run(*command, cwd=ROOT, **env):
    print('>', *command, flush=True)
    code = subprocess.run([str(c) for c in command], cwd=cwd, env={**os.environ, **env}).returncode
    if code:
        raise SystemExit(code)


def python(script, *more):
    run(sys.executable, '-B', script, *more)


def build(a):
    run('cmake', '-S', HERE, '-B', TOOLS, '-A', 'x64')
    run('cmake', '--build', TOOLS, '--config', 'Release')
    run('cargo', 'xtask', 'build', '--plugin-only', cwd=ROOT / 'rust')


def test(a):
    run('cargo', 'test', '--locked', '-p', 'cvr-render', '--lib', '--', '--test-threads=1', 'virtual_geometry', 'queue_dispatch', cwd=ROOT / 'rust')
    if a.debug:
        run('cargo', 'test', '--locked', '-p', 'cvr-render', '--lib', 'virtual_geometry::groups', '--', '--test-threads=1', '--nocapture', cwd=ROOT / 'rust', CVR_D3D12_DEBUG='1')
    for name in ('vg_tests', 'vg_lod_tests', 'vg_tree_tests', 'vg_cache_tests'):
        run(TOOLS / 'Release' / f'{name}.exe')
    run(sys.executable, '-B', '-I', SPEC / 'test_verify.py')


def cook(a):
    run(TOOLS / 'Release/vg_lod_tool.exe', a.what)


def capture(a):
    python(HERE / 'session.py', 'shot', a.what, *a.more)


def bench(a):
    python(HERE / 'ab.py', a.what, *a.more)


def analyze(a):
    python(HERE / 'deliver_v2.py', *a.more)


def verify(a):
    run(sys.executable, '-B', '-I', SPEC / 'verify.py', a.what or ROOT / 'build/vg-delivery/candidate')


SOURCES = 'rust', 'tools', 'mods', 'src', 'externals', 'CMakeLists.txt', 'CMakePresets.json'
BUILT = ROOT / 'build/patchday/sdk25-build/bin/red4ext/plugins/cyberpunkvrport/Release/cyberpunkvrport.dll'


def sha(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def deployed():
    return Path(json.loads(max((ROOT / 'build').glob('roomscale-plugin-deploy-*/deployment.json')).read_text(encoding='utf-8-sig'))['Target'])


def complete(a):
    git = lambda *c: subprocess.run(['git', '-C', str(ROOT), *c], capture_output=True, text=True, encoding='utf-8', check=True).stdout.split('\n')[:-1]  # noqa: E731
    there = [s for s in SOURCES if (ROOT / s).exists()]
    wrong = [f'lost: {f}' for f in git('ls-files', '--deleted', '--', *there)]
    wrong += [f'changed: {f}' for f in git('diff', '--name-only', 'HEAD', '--', *there) if (ROOT / f).exists()]
    wrong += [f'not in git: {f}' for f in git('ls-files', '--others', '--exclude-standard', '--', *there)]
    print('commit', git('rev-parse', 'HEAD')[0], f'{len(git("ls-files", "--", *there))} files')
    want = Path(a.what) if a.what else BUILT
    if want.is_file() and list((ROOT / 'build').glob('roomscale-plugin-deploy-*/deployment.json')):
        installed = deployed()
        print(f'{want}: {sha(want)}\n{installed}: {sha(installed)}')
        if sha(want) != sha(installed):
            wrong.append('the plugin in the game is another one')
        newer = [f for f in git('ls-files', '--', 'rust') if f.endswith(('.rs', '.hlsl', '.toml')) and (ROOT / f).exists() and (ROOT / f).stat().st_mtime > want.stat().st_mtime]
        tests = [f for f in newer if f.endswith('_tests.rs') and f"#[cfg(test)]\nmod {Path(f).stem};" in (ROOT / f).with_name('mod.rs').read_text(encoding='utf-8')]
        for f in tests:  # (a module for the tests alone: the plugin is the same file with and without it)
            print(f'newer than the plugin, and not in it: {f}')
        wrong += [f'written after the plugin was built: {f}' for f in newer if f not in tests]
        import session
        if session.vr_bench.game_running():
            module = Path(subprocess.run(['powershell', '-NoProfile', '-Command', f'(Get-Process -Id {session.pid()}).Modules | Where-Object ModuleName -eq {installed.name} | ForEach-Object FileName'],
                                         capture_output=True, text=True).stdout.strip())
            print('the running game has', module)
            if module != installed:
                wrong.append(f'the running game has another module: {module}')
    elif a.what:
        wrong.append(f'no {want}')
    print(*wrong or ['complete'], sep='\n')
    raise SystemExit(1 if wrong else 0)


def rollback(a):
    python(HERE / 'session.py', 'close')
    game = deployed()
    ini = game.parent / 'config/vrport.ini'
    on = [line.strip() for line in ini.read_text(encoding='utf-8', errors='replace').splitlines() if line.strip().startswith('xr_virtual_geometry')] if ini.is_file() else []
    print(f'{ini}: {on or "no key: off"}')
    if a.what:
        shutil.copy2(a.what, game)
    print(f'{game}: {sha(game)}')


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    steps = dict(build=build, test=test, cook=cook, capture=capture, bench=bench, analyze=analyze, verify=verify, rollback=rollback, complete=complete)
    p.add_argument('step', choices=steps)
    p.add_argument('what', nargs='?')
    p.add_argument('--debug', action='store_true')
    argv = sys.argv[1:]
    at = argv.index('--') if '--' in argv else len(argv)
    a = p.parse_args(argv[:at])
    a.more = argv[at + 1:]
    if a.step in ('cook', 'capture', 'bench') and not a.what:
        p.error(f'{a.step}: what?')
    steps[a.step](a)


if __name__ == '__main__':
    main()
