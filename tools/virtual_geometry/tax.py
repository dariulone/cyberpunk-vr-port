"""tax.py -- what the virtual geometry costs while it is off: the port of the commit before any of it against this one in mode 0.

    py -3.13 -B tools/virtual_geometry/tax.py --old FOLDER [--pairs 4] [--save AutoSave-4] --out FILE

FOLDER holds that commit's cyberpunkvrport.dll and .pdb. A launch each, in the order old new new old ...; in every one
three windows of the scheduler's events (critical_path.cpp) with the port's own frame profile. The DLL that was installed and
the port's settings are put back whatever happens, and the hash is compared."""
import argparse
import hashlib
import json
import shutil
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

import critical_path
import session
from critical_path import hitch_bench

DLL = session.vr_bench.DLL


def sha(p):
    return hashlib.sha256(p.read_bytes()).hexdigest()


def windows(folder, n, seconds):
    g, exe = session.game(), critical_path.tool()
    for k in range(n):
        etl, tags, out = folder / 'w.etl', folder / 'w.txt', folder / 'w.tsv'
        recorder = subprocess.Popen([exe, 'record', etl], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        if 'recording' not in recorder.stdout.readline():
            raise SystemExit('no trace: is this an elevated shell?')
        first = g.u64('CyberpunkVR_FrameProfileCount')
        time.sleep(seconds)
        r = hitch_bench.profile_records(g, first, g.u64('CyberpunkVR_FrameProfileCount'))
        said, _ = recorder.communicate('\n')
        if recorder.returncode:
            raise SystemExit(f'the trace is not whole: {said[-200:]}')
        tags.write_text(''.join(f'{x["present"]} {round(x["interval"] * 1000)} w\n' for x in r))
        subprocess.run([exe, 'analyse', etl, str(session.pid()), tags, out], check=True, capture_output=True, text=True)
        etl.unlink()
        paths = [line.split('\t') for line in out.read_text().splitlines()[1:]]
        yield dict(window=k, frames=len(paths), critical=statistics.median(float(p[3]) for p in paths), work=statistics.median(float(p[7]) for p in paths),
                   gpu=statistics.median(x['gpu'] for x in r), interval=statistics.median(x['interval'] for x in r))


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--old', type=Path, required=True)
    p.add_argument('--pairs', type=int, default=4)
    p.add_argument('--save', default='AutoSave-4')
    p.add_argument('--seconds', type=float, default=8)
    p.add_argument('--out', type=Path, required=True)
    a = p.parse_args()
    files = {'old': a.old / DLL.name}
    if session.vr_bench.game_running():
        raise SystemExit('close the game first')
    with tempfile.TemporaryDirectory(prefix='vg-tax-') as folder:
        folder = Path(folder)
        for f in (DLL, DLL.with_suffix('.pdb')):
            shutil.copy2(f, folder / f.name)
        files['new'] = folder / DLL.name
        want, ini = sha(DLL), session.vr_bench.INI.read_bytes()  # (a port may write its settings anew, without the keys it does not know)
        try:
            for n in range(a.pairs):
                for which in ('old', 'new')[::1 - n % 2 * 2]:
                    for suffix in ('.dll', '.pdb'):
                        shutil.copy2(files[which].with_suffix(suffix), DLL.with_suffix(suffix))
                    session.vr_bench.INI.write_bytes(ini)
                    session.launch(a.save)
                    try:
                        session.sim().head(yaw=0., pitch=0., roll=0., pos=(0., 1.7, 0.))
                        time.sleep(40)
                        for w in windows(folder, 3, a.seconds):
                            row = dict(build=which, launch=n, dllSha256=sha(DLL), at=time.strftime('%Y-%m-%dT%H:%M:%S'), **w)
                            print(json.dumps(row), flush=True)
                            with open(a.out, 'a', encoding='utf-8') as f:
                                f.write(json.dumps(row) + '\n')
                    finally:
                        session.close()
        finally:
            for f in (DLL, DLL.with_suffix('.pdb')):
                shutil.copy2(folder / f.name, f)
            session.vr_bench.INI.write_bytes(ini)
            if sha(DLL) != want:
                raise SystemExit(f'{DLL} IS NOT WHAT IT WAS')
            print('the DLL that was installed is back')


if __name__ == '__main__':
    main()
