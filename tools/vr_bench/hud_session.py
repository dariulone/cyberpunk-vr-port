"""HUD SESSION: one owned game launch kept running between commands, for looking at the HUD -- both eyes as the runtime
shows them (the OpenXR simulator's composed preview, every layer in it), single pictures and bursts of consecutive
frames, under any setting of vrport.ini, on foot and in a car.

    py -3.13 -B tools/vr_bench/hud_session.py start [--save AutoSave-4] [--eye 1200x1296]
    py -3.13 -B tools/vr_bench/hud_session.py run "<commands>"      # ';' separated, see below
    py -3.13 -B tools/vr_bench/hud_session.py stop

Commands: `ini k=v [k=v ...]` (values over the session's base vrport.ini; `ini` alone: the base back), `dev <line>` (a
development command, dev_cmd.rs), `pose yaw pitch [roll] [x y z]` (the head, degrees / metres from the start), `wait s`,
`shot name`, `burst n name` (n consecutive composed frames), `across n name <line>` (a burst across a development
command), `steps n name yaw pitch` (a burst whose head steps to that pose at its first frame), `set Export=value`,
`get Export [n]`, `getf Export [n]` (floats), `until Export=value timeout` (how long it took), `log pattern` (the port's
log lines since the session's start), `turn name seconds yaw0 yaw1 n` (n pictures while the head turns), `key name ms`
(a key on the game's window), `hold key ms shot` (a picture while it is held), `layers` (what the runtime was handed).
The simulator's controllers (L or R; head-relative metres x right, y up, -z ahead; yaw/pitch degrees): `hand R x y z yaw
pitch [s]` (glides there), `grip R v`, `trigger R v`, `swing R n name s x y z yaw pitch [release]` (a burst of n frames
while the hand glides there in s seconds, its grip opened at the end with `release`), `handrest` (both put back).
`rec name [seconds]` records the simulator's preview window (both eyes as composed) to build/hud-session/<name>.mp4
with ffmpeg's gdigrab (H.264, 60 fps, CRF 18; the ffmpeg binary from CVR_FFMPEG), `recstop` ends it early; a recording
still running when the commands end is waited for.
Pictures go to build/hud-session/<name>.png. vrport.ini, the simulator's preview and the dev marker go back on `stop`.
"""
import argparse
import ctypes as c
import json
import math
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path[:0] = [str(HERE), str(ROOT / 'tools/swimming_tests'), str(ROOT / 'tools/single_pass_tests'),
                str(ROOT / 'tools/quickboot_tests'), str(ROOT / 'tools/roomscale_tests')]
import vr_bench as vb  # noqa: E402
import hitch_bench as hb  # noqa: E402
import gpu_features as gf  # noqa: E402

OUT = ROOT / 'build/hud-session'
STATE = OUT / 'session.json'
LAUNCH = OUT / 'launch-state.json'
SIM_SETTINGS = vb.SIM / 'settings.json'


def load():
    return json.loads(STATE.read_text(encoding='utf-8'))


def save(s):
    STATE.write_text(json.dumps(s, indent=2), encoding='utf-8')


def png(bmp, path):
    from PIL import Image
    Image.open(bmp).save(path)


def start(args):
    if vb.game_running():
        raise SystemExit('the game is already running')
    OUT.mkdir(parents=True, exist_ok=True)
    w, h = (int(v) for v in args.eye.split('x'))
    s = dict(ini=vb.INI.read_bytes().decode('utf-8'), sim=SIM_SETTINGS.read_bytes().decode('utf-8'),
             marker=not hb.DEV_MARKER.exists(), logStart=0)
    save(s)
    values = dict(v.split('=', 1) for v in args.ini)
    if values:
        gf.write_ini(gf.ini_with(s['ini'], values))
    hb.DEV_MARKER.write_text('hud session\n', encoding='ascii')
    hb.DEV_FILE.unlink(missing_ok=True)
    # geometry_cost_live's preview size is replaced by this session's: both eyes side by side
    sim = json.loads(s['sim'])
    sim.update(window_width=2 * w, window_height=h, preview_fps=90)
    SIM_SETTINGS.write_text(json.dumps(sim, indent=2), encoding='utf-8')
    import preview_settings
    patched = ('import sys; sys.path[:0]=%r\nimport preview_settings as p\np.PreviewSettings.TEST_WINDOW=dict(window_width=%d,window_height=%d)\n'
               'import runpy\nsys.argv=[%r]+sys.argv[1:]\nrunpy.run_path(%r, run_name="__main__")\n'
               % ([str(ROOT / 'tools/single_pass_tests')], 2 * w, h, str(vb.LIVE), str(vb.LIVE)))
    LAUNCH.unlink(missing_ok=True)

    def live(step, *extra, timeout=420):
        r = subprocess.run([sys.executable, '-B', '-c', patched, step, '--state', str(LAUNCH), *extra],
                           capture_output=True, text=True, errors='replace', timeout=timeout)
        print((r.stdout + r.stderr).strip()[-1500:], flush=True)
        if r.returncode:
            raise SystemExit(f'{step} failed')
    live('launch', '--timeout', '300', '--save', args.save)
    if json.loads(LAUNCH.read_text(encoding='utf-8')).get('startup', {}).get('awaitingContinue'):
        live('continue', '--timeout', '90')
    s['pid'] = json.loads(LAUNCH.read_text(encoding='utf-8'))['pid']
    s['base'] = vb.sim_base()
    save(s)
    print('session', s['pid'], s['base'], flush=True)


def pose(s, yaw, pitch, roll=0.0, x=0.0, y=0.0, z=0.0):
    b = s['base']
    r = math.radians  # the simulator's angles are radians
    vb.sim_send('head_pose_command.json', json.dumps(dict(x=b['x'] + x, y=b['y'] + y, z=b['z'] + z, yaw=b['yaw'] + r(yaw),
                                                          pitch=b['pitch'] + r(pitch), roll=r(roll))))


def screenshot(name):
    request = vb.SIM / 'screenshot_request.json'
    t = time.time()
    request.write_text(json.dumps(dict(eye='both', layer='all')))
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        st = vb.SIM / 'screenshot_status.json'
        if st.exists() and st.stat().st_mtime >= t:
            time.sleep(0.05)
            OUT.joinpath(name).parent.mkdir(parents=True, exist_ok=True)
            png(vb.SIM / 'screenshot.bmp', OUT / f'{name}.png')
            return
        time.sleep(0.05)
    raise TimeoutError('no screenshot')


def burst(n, name, step=None):
    done = vb.SIM / 'burst_done.json'
    done.unlink(missing_ok=True)
    cmd = dict(frames=n)
    if step:
        cmd['pose'] = step
    vb.sim_send('burst_command.json', json.dumps(cmd))
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline and not done.exists():
        time.sleep(0.1)
    if not done.exists():
        raise TimeoutError('no burst')
    time.sleep(0.2)
    folder = OUT / name
    shutil.rmtree(folder, ignore_errors=True)
    folder.mkdir(parents=True)
    for f in sorted(vb.SIM.glob('burst_[0-9]*.bmp')):
        png(f, folder / (f.stem + '.png'))
    shutil.copy2(vb.SIM / 'burst_manifest.json', folder / 'manifest.json')
    print('burst', name, done.read_text().strip(), flush=True)


def symbol(pid, name):
    from live_symbols import resolve
    s = load()  # reading the PDB takes seconds: each address once a session
    known = s.setdefault('symbols', {})
    if name not in known:
        known[name] = int(resolve(pid, vb.DLL, [name])[name], 16)
        save(s)
    return known[name]


def press(pid, key, ms, shot=None):
    import launch_to_save as boot
    row = boot.only_visible_window(boot.windows_for(pid), boot.GAME_CLASS)
    vk = {'space': 0x20, 'escape': 0x1B, 'tab': 0x09, 'm': 0x4D, 'i': 0x49, 'f': 0x46, 'e': 0x45, 'w': 0x57, 'caps': 0x14,
          'f10': 0x79}.get(key.lower()) or ord(key.upper())
    u = c.windll.user32
    u.SetForegroundWindow(row['hwnd'] if isinstance(row, dict) else row)
    time.sleep(0.2)
    u.keybd_event(vk, u.MapVirtualKeyW(vk, 0), 0, 0)
    time.sleep(ms / 1000)
    if shot:
        screenshot(shot)
    u.keybd_event(vk, u.MapVirtualKeyW(vk, 0), 2, 0)


class Hands:
    """The simulator's two controllers through PadGate (tools/roomscale_tests/simulator_input.py), opened on first use."""
    LAYOUT = 44

    def __init__(self, pid):
        sys.path[:0] = [str(ROOT / 'tools/roomscale_tests'), str(ROOT / 'tools/sim_harness')]
        from simulator_input import PadGate
        sim = Path(json.loads(Path(os.environ['LOCALAPPDATA'], 'openxr/1/active_runtime.json').read_text())['runtime']['library_path']) \
            if Path(os.environ['LOCALAPPDATA'], 'openxr/1/active_runtime.json').exists() else vb.SIM_DLL
        self.pad = PadGate(pid, vb.GAME, sim).__enter__()
        self.saved = [self.pad.r.read(c_, self.LAYOUT) for c_ in self.pad.controllers]

    def addr(self, side):
        return self.pad.controllers[0 if side.upper().startswith('L') else 1]

    def pose(self, side):
        x, y, z, yaw, pitch = struct.unpack('<5f', self.pad.r.read(self.addr(side), 20))
        return [x, y, z, math.degrees(yaw), math.degrees(pitch)]

    def put(self, side, v):
        self.pad.write(self.addr(side), struct.pack('<5f', v[0], v[1], v[2], math.radians(v[3]), math.radians(v[4])))

    def glide(self, side, to, seconds):
        start = self.pose(side)
        n = max(1, int(seconds / 0.005))
        t0 = time.perf_counter()
        for i in range(1, n + 1):
            u = i / n
            u = u * u * (3 - 2 * u)
            self.put(side, [a + (b - a) * u for a, b in zip(start, to)])
            while time.perf_counter() < t0 + seconds * i / n:
                pass

    def value(self, side, which, v):
        a = self.addr(side)
        click, at = (21, 28) if which == 'trigger' else (22, 32)
        self.pad.write(a + click, bytes([1 if v > 0.5 else 0]))
        self.pad.write(a + at, struct.pack('<f', v))

    def rest(self):
        for c_, data in zip(self.pad.controllers, self.saved):
            self.pad.write(c_, data)

    def close(self):
        try:
            self.rest()
        finally:
            self.pad.__exit__(None, None, None)


def run(args):
    s = load()
    pid = s['pid']
    if not vb.game_running():
        raise SystemExit('the game is not running any more')
    game = None
    hands = None
    recorder = None
    for raw in args.commands.split(';'):
        raw = raw.strip()
        if not raw:
            continue
        cmd, _, rest = raw.partition(' ')
        a = rest.split()
        if cmd == 'ini':
            values = dict(v.split('=', 1) for v in a)
            gf.write_ini(gf.ini_with(s['ini'], values) if values else s['ini'])
            time.sleep(1.2)
        elif cmd == 'dev':
            print('dev', hb.dev(rest)['answer'], flush=True)
        elif cmd == 'pose':
            pose(s, *(float(v) for v in a))
        elif cmd == 'wait':
            time.sleep(float(a[0]))
        elif cmd == 'shot':
            screenshot(a[0])
            print('shot', a[0], flush=True)
        elif cmd == 'burst':
            burst(int(a[0]), a[1])
        elif cmd == 'across':
            tmp = hb.DEV_FILE.with_suffix('.tmp')
            tmp.write_text(' '.join(a[2:]) + '\n', encoding='ascii')
            tmp.replace(hb.DEV_FILE)
            burst(int(a[0]), a[1])
        elif cmd == 'steps':
            b = s['base']
            burst(int(a[0]), a[1], dict(x=b['x'], y=b['y'], z=b['z'], yaw=b['yaw'] + math.radians(float(a[2])),
                                  pitch=b['pitch'] + math.radians(float(a[3])), roll=0.0))
        elif cmd == 'turn':
            name, seconds, y0, y1, n = a[0], float(a[1]), float(a[2]), float(a[3]), int(a[4])
            t0 = time.monotonic()
            for i in range(n):
                f = i / max(1, n - 1)
                pose(s, y0 + (y1 - y0) * f, 0.0)
                while time.monotonic() < t0 + seconds * f:
                    time.sleep(0.005)
                screenshot(f'{name}/{i:03d}')
            print('turn', name, flush=True)
        elif cmd in ('set', 'get', 'getf'):
            game = game or vb.Game(pid, symbols=['CyberpunkVR_RuntimeDiagnostics'])
            name, _, value = a[0].partition('=')
            address = symbol(pid, name)
            if cmd == 'set':
                v = struct.pack('<f', float(value)) if '.' in value else struct.pack('<I', int(value, 0) & 0xFFFFFFFF)
                game.write(address, v)
            else:
                n = int(a[1]) if len(a) > 1 else 1
                print(name, struct.unpack(f'<{n}{"f" if cmd == "getf" else "q"}', game.read(address, n * (4 if cmd == "getf" else 8))), flush=True)
        elif cmd == 'roll':
            # a hand's roll about where it points, degrees (the port's CyberpunkVR_SimGripRollDeg: the simulator's pose has none)
            game = game or vb.Game(pid, symbols=['CyberpunkVR_RuntimeDiagnostics'])
            at = symbol(pid, 'CyberpunkVR_SimGripRollDeg') + (0 if a[0].upper().startswith('L') else 4)
            to, seconds = float(a[1]), float(a[2]) if len(a) > 2 else 0.0
            was = struct.unpack('<f', game.read(at, 4))[0]
            n = max(1, int(seconds / 0.01))
            for i in range(1, n + 1):
                game.write(at, struct.pack('<f', was + (to - was) * i / n))
                if n > 1:
                    time.sleep(0.01)
            print('roll', *a, flush=True)
        elif cmd == 'until':
            game = game or vb.Game(pid, symbols=['CyberpunkVR_RuntimeDiagnostics'])
            name, _, value = a[0].partition('=')
            address, t0 = symbol(pid, name), time.monotonic()
            while time.monotonic() - t0 < float(a[1]) and struct.unpack('<I', game.read(address, 4))[0] != int(value):
                time.sleep(0.005)
            print(f'until {a[0]}: {time.monotonic() - t0:.3f} s', flush=True)
        elif cmd == 'log':
            text = hb.PORT_LOG.read_text(encoding='utf-8', errors='replace')
            lines = [l for l in text.splitlines() if re.search(rest, l)]
            print('\n'.join(lines[-60:]), flush=True)
        elif cmd == 'key':
            press(pid, a[0], float(a[1]) if len(a) > 1 else 80)
        elif cmd == 'hold':
            press(pid, a[0], float(a[1]), a[2])
            print('hold', a[0], a[2], flush=True)
        elif cmd in ('hand', 'grip', 'trigger', 'swing', 'handrest'):
            hands = hands or Hands(pid)
            if cmd == 'hand':
                hands.glide(a[0], [float(v) for v in a[1:6]], float(a[6]) if len(a) > 6 else 0.3)
            elif cmd in ('grip', 'trigger'):
                hands.value(a[0], cmd, float(a[1]))
            elif cmd == 'handrest':
                hands.rest()
            else:
                import threading
                side, n, name, seconds = a[0], int(a[1]), a[2], float(a[3])
                to = [float(v) for v in a[4:9]]
                release = len(a) > 9 and a[9] == 'release'

                def motion():
                    time.sleep(0.15)
                    hands.glide(side, to, seconds)
                    if release:
                        hands.value(side, 'grip', 0.0)
                th = threading.Thread(target=motion)
                th.start()
                burst(n, name)
                th.join()
            print(cmd, ' '.join(a), flush=True)
        elif cmd == 'rec':
            OUT.mkdir(parents=True, exist_ok=True)
            path = OUT / f'{a[0]}.mp4'
            path.unlink(missing_ok=True)
            hwnd = preview_window(pid)
            ff = os.environ.get('CVR_FFMPEG')
            if not ff or not hwnd:
                raise SystemExit('rec: set CVR_FFMPEG to an ffmpeg.exe; the preview window: %s' % hwnd)
            seconds = a[1] if len(a) > 1 else '60'
            recorder = subprocess.Popen([ff, '-y', '-hide_banner', '-loglevel', 'error', '-f', 'gdigrab', '-framerate', '60',
                                         '-i', f'hwnd={hwnd}', '-t', seconds, '-vf', 'crop=trunc(iw/2)*2:trunc(ih/2)*2',
                                         '-c:v', 'libx264', '-preset', 'veryfast', '-crf', '18', '-pix_fmt', 'yuv420p',
                                         '-movflags', '+faststart', str(path)], stdin=subprocess.PIPE)
            time.sleep(0.5)
            print('rec', path, flush=True)
        elif cmd == 'recstop':
            if recorder:
                try:
                    recorder.communicate(b'q', timeout=20)
                except subprocess.TimeoutExpired:
                    recorder.kill()
                recorder = None
            print('recstop', flush=True)
        elif cmd == 'layers':
            st = vb.sim_status()
            print(json.dumps({k: v for k, v in st.items() if 'layer' in k.lower() or 'quad' in k.lower()}, indent=1), flush=True)
        else:
            raise SystemExit(f'unknown command {raw!r}')
    if game:
        game.close()
    if hands:
        hands.pad.__exit__(None, None, None)
    if recorder:
        recorder.wait(timeout=120)


def preview_window(pid):
    """The simulator's preview window in the game's process (its class 'OpenXR Simulator')."""
    from ctypes import wintypes as w
    u = c.windll.user32
    found = []

    @c.WINFUNCTYPE(c.c_bool, w.HWND, w.LPARAM)
    def each(h, _l):
        owner = w.DWORD()
        u.GetWindowThreadProcessId(h, c.byref(owner))
        cls = c.create_unicode_buffer(64)
        u.GetClassNameW(h, cls, 64)
        if owner.value == pid and cls.value == 'OpenXR Simulator' and u.IsWindowVisible(h):
            found.append(h)
        return True
    u.EnumWindows(each, 0)
    return found[0] if found else None


def stop(_args):
    s = load() if STATE.exists() else {}
    if LAUNCH.exists() and vb.game_running():
        r = subprocess.run([sys.executable, '-B', str(vb.LIVE), 'close', '--state', str(LAUNCH)], capture_output=True, text=True,
                           errors='replace', timeout=180)
        print((r.stdout + r.stderr).strip()[-800:], flush=True)
    if s.get('ini') is not None:
        vb.INI.write_bytes(s['ini'].encode('utf-8'))
    if s.get('sim') is not None:
        SIM_SETTINGS.write_bytes(s['sim'].encode('utf-8'))
    if s.get('marker'):
        hb.DEV_MARKER.unlink(missing_ok=True)
    print('closed, settings back; game running:', vb.game_running(), flush=True)


def main():
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = p.add_subparsers(dest='cmd', required=True)
    q = sub.add_parser('start')
    q.add_argument('--save', default='AutoSave-4')
    q.add_argument('--eye', default='1200x1296')
    q.add_argument('--ini', action='append', default=[])
    q.set_defaults(f=start)
    q = sub.add_parser('run')
    q.add_argument('commands')
    q.set_defaults(f=run)
    q = sub.add_parser('stop')
    q.set_defaults(f=stop)
    args = p.parse_args()
    args.f(args)


if __name__ == '__main__':
    main()
