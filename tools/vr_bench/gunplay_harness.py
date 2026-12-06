"""Unified VR gunplay, holster, recoil & combat video/frame-by-frame test harness.

Uses the OpenXR Simulator harness build (`SimXR_HarnessVersion >= 3`), QuickBoot save autostart,
native composited eye screenshots (`Sim.shot`) and 60fps MP4 capture (`Sim.record_start`),
ffmpeg H.264 transcoding + exact frame-by-frame extraction + labeled contact sheets,
dev_cmd control, PDB symbol peeks, and Telegram progress reporting.

CLI usage:
    py -3.13 -B tools/vr_bench/gunplay_harness.py start --save AutoSave-1
    py -3.13 -B tools/vr_bench/gunplay_harness.py stop
    py -3.13 -B tools/vr_bench/gunplay_harness.py smoke --save AutoSave-1
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import time
from pathlib import Path
from typing import Callable

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
for extra in (HERE, ROOT / 'tools/sim_harness', ROOT / 'tools/quickboot_tests',
              ROOT / 'tools/roomscale_tests', ROOT / 'tools/swimming_tests',
              ROOT / 'tools/single_pass_tests'):
    if str(extra) not in sys.path:
        sys.path.insert(0, str(extra))

import telegram as tg  # noqa: E402
from simxr import Sim, game_pid, quat_ypr  # noqa: E402

GAME_DIR = Path(r'C:\Program Files (x86)\Steam\steamapps\common\Cyberpunk 2077')
GAME_EXE = GAME_DIR / 'bin' / 'x64' / 'Cyberpunk2077.exe'
PLUGIN_DIR = GAME_DIR / 'cyberpunkvrport'
PLUGIN_DLL = PLUGIN_DIR / 'cyberpunkvrport.dll'
PLUGIN_LOG_DIR = PLUGIN_DIR / 'log'
PORT_LOG = PLUGIN_LOG_DIR / 'cyberpunkvrport.log'
DEV_MARKER = GAME_EXE.parent / 'cvr_dev_commands'
DEV_FILE = PLUGIN_LOG_DIR / 'dev_cmd.txt'
INI_FILE = PLUGIN_DIR / 'config' / 'vrport.ini'

SIM_DLL = Path(os.environ.get('CVR_SIM_HARNESS_DLL')
               or r'C:\Users\lone33\Desktop\OpenXR-Simulator-harness\openxr_simulator.dll')
REGISTER_PS1 = Path(r'C:\Users\lone33\Desktop\OpenXR-Simulator\scripts\register-runtime.ps1')
FFMPEG = Path(os.environ.get('CVR_FFMPEG')
              or r'C:\Temp\claude\5ea3967631f39283\297b8541-f138-4ccf-8389-5b56dd2abe28\scratchpad\np\Lib\site-packages\imageio_ffmpeg\binaries\ffmpeg-win-x86_64-v9.0.2.exe')

OUT_ROOT = ROOT / 'build' / 'gunplay-harness'
STATE_FILE = OUT_ROOT / 'session.json'


def dll_sha256_short() -> str:
    h = hashlib.sha256()
    with open(PLUGIN_DLL, 'rb') as f:
        for chunk in iter(lambda: f.read(1 << 20), b''):
            h.update(chunk)
    return h.hexdigest()[:16].upper()


def stop_game(timeout: float = 20.0) -> None:
    subprocess.run(
        ['powershell', '-NoProfile', '-Command',
         "Get-Process -Name Cyberpunk2077 -ErrorAction SilentlyContinue | Stop-Process -Force"],
        capture_output=True, text=True, timeout=30
    )
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        r = subprocess.run(
            ['powershell', '-NoProfile', '-Command',
             "(Get-Process -Name Cyberpunk2077 -ErrorAction SilentlyContinue | Measure-Object).Count"],
            capture_output=True, text=True
        )
        if r.stdout.strip() == '0':
            return
        time.sleep(0.2)


def register_simulator(sim_dll: Path = SIM_DLL) -> None:
    sim_abs = sim_dll.resolve()
    if not sim_abs.is_file():
        raise FileNotFoundError(f'OpenXR Simulator harness DLL not found: {sim_abs}')
    r = subprocess.run(
        ['powershell', '-NoProfile', '-ExecutionPolicy', 'Bypass',
         '-File', str(REGISTER_PS1), '-RuntimePath', str(sim_abs), '-MessageTime', '0'],
        capture_output=True, text=True, errors='replace', timeout=30
    )
    if r.returncode != 0:
        raise RuntimeError(f'register-runtime.ps1 failed ({r.returncode}): {r.stdout}\n{r.stderr}')


def transcode_h264(src_mp4: Path, dst_mp4: Path, crf: int = 18, max_width: int = 1280) -> Path:
    if not FFMPEG.is_file():
        raise FileNotFoundError(f'ffmpeg not found: {FFMPEG}')
    vf = f"scale='min({max_width},iw)':-2,crop=trunc(iw/2)*2:trunc(ih/2)*2"
    cmd = [
        str(FFMPEG), '-y', '-hide_banner', '-loglevel', 'error',
        '-i', str(src_mp4),
        '-vf', vf,
        '-c:v', 'libx264', '-preset', 'medium', '-crf', str(crf),
        '-pix_fmt', 'yuv420p', '-movflags', '+faststart',
        str(dst_mp4),
    ]
    r = subprocess.run(cmd, capture_output=True, text=True, errors='replace', timeout=180)
    if r.returncode != 0:
        raise RuntimeError(f'ffmpeg transcode failed: {r.stderr}')
    return dst_mp4


def extract_frames(mp4: Path, out_dir: Path, fps: float | None = None,
                   start_s: float | None = None, duration_s: float | None = None) -> list[Path]:
    out_dir.mkdir(parents=True, exist_ok=True)
    for old in out_dir.glob('frame_*.png'):
        old.unlink()
    cmd = [str(FFMPEG), '-y', '-hide_banner', '-loglevel', 'error']
    if start_s is not None:
        cmd += ['-ss', f'{start_s:.3f}']
    cmd += ['-i', str(mp4)]
    if duration_s is not None:
        cmd += ['-t', f'{duration_s:.3f}']
    if fps is not None:
        cmd += ['-vf', f'fps={fps}']
    else:
        cmd += ['-fps_mode', 'passthrough']
    cmd += [str(out_dir / 'frame_%04d.png')]
    r = subprocess.run(cmd, capture_output=True, text=True, errors='replace', timeout=120)
    if r.returncode != 0:
        raise RuntimeError(f'ffmpeg extract_frames failed: {r.stderr}')
    return sorted(out_dir.glob('frame_*.png'))


def make_contact_sheet(
    frames: list[Path],
    out_jpg: Path,
    cols: int = 4,
    max_tiles: int = 16,
    crop_norm: tuple[float, float, float, float] | None = None,
    tile_w: int = 480,
    fps_hint: float = 30.0,
    title: str = '',
) -> Path:
    """Build a crisp labeled frame-by-frame contact sheet JPG for visual micro-movement inspection."""
    from PIL import Image, ImageDraw

    if not frames:
        raise ValueError('make_contact_sheet: no frames')
    if len(frames) > max_tiles:
        idxs = [round(i * (len(frames) - 1) / (max_tiles - 1)) for i in range(max_tiles)]
    else:
        idxs = list(range(len(frames)))

    tiles = []
    for idx in idxs:
        im = Image.open(frames[idx]).convert('RGB')
        if crop_norm is not None:
            x0, y0, x1, y1 = crop_norm
            w, h = im.size
            im = im.crop((int(w * x0), int(h * y0), int(w * x1), int(h * y1)))
        tw = tile_w
        th = max(2, int(round(im.height * tw / max(1, im.width))))
        im = im.resize((tw, th), Image.Resampling.LANCZOS)
        draw = ImageDraw.Draw(im)
        t_s = idx / max(1e-3, fps_hint)
        label = f'#{idx:03d} ({t_s:.2f}s)'
        draw.rectangle((4, 4, 4 + len(label) * 7 + 10, 24), fill=(0, 0, 0))
        draw.text((9, 8), label, fill=(255, 255, 0))
        tiles.append(im)

    tw, th = tiles[0].size
    rows = (len(tiles) + cols - 1) // cols
    header = 30 if title else 0
    sheet = Image.new('RGB', (cols * tw, header + rows * th), (16, 16, 16))
    if title:
        draw = ImageDraw.Draw(sheet)
        draw.text((10, 8), title, fill=(240, 240, 240))
    for i, tile in enumerate(tiles):
        r, c = divmod(i, cols)
        sheet.paste(tile, (c * tw, header + r * th))
    out_jpg.parent.mkdir(parents=True, exist_ok=True)
    sheet.save(out_jpg, quality=92)
    return out_jpg


class GunplayHarness:
    """High-level controller for an owned Cyberpunk 2077 OpenXR Simulator session."""

    def __init__(self, pid: int | None = None, sim: Sim | None = None, created_marker: bool = False):
        self.pid = pid or game_pid()
        self.sim = sim or Sim(pid=self.pid, focus_away=True)
        self.created_marker = created_marker
        self._symbols: dict[str, int] = {}

    @classmethod
    def launch(cls, save: str = 'AutoSave-1', timeout: int = 300,
               ini_overrides: dict[str, str] | None = None) -> 'GunplayHarness':
        stop_game()
        register_simulator(SIM_DLL)
        OUT_ROOT.mkdir(parents=True, exist_ok=True)

        created_marker = not DEV_MARKER.exists()
        DEV_MARKER.write_text('gunplay harness\n', encoding='ascii')
        DEV_FILE.unlink(missing_ok=True)

        orig_ini = INI_FILE.read_bytes() if INI_FILE.exists() else None
        if ini_overrides and orig_ini is not None:
            text = orig_ini.decode('utf-8', errors='replace')
            for k, v in ini_overrides.items():
                pat = re.compile(rf'(?m)^{re.escape(k)}\s*=.*$')
                if pat.search(text):
                    text = pat.sub(f'{k}={v}', text)
                else:
                    text += f'\n{k}={v}\n'
            INI_FILE.write_text(text, encoding='utf-8')

        # Clear stale capture_status.json so a fresh simulator process starting at seq=1 never collides with seq0=1
        (Path(os.environ['LOCALAPPDATA']) / 'OpenXR-Simulator' / 'capture_status.json').unlink(missing_ok=True)
        cmd = [
            sys.executable, '-B', str(ROOT / 'tools/quickboot_tests/launch_to_save.py'),
            '--no-focus', '--timeout', str(timeout), '--save', save, '--simulator', str(SIM_DLL.resolve())
        ]
        r = subprocess.run(cmd, capture_output=True, text=True, errors='replace', timeout=timeout + 60)
        if r.returncode != 0:
            raise RuntimeError(f'launch_to_save failed ({r.returncode}):\n{r.stdout[-2000:]}\n{r.stderr[-1000:]}')

        pid = game_pid()
        sim = Sim(pid=pid, focus_away=True)
        h = cls(pid=pid, sim=sim, created_marker=created_marker)
        STATE_FILE.write_text(json.dumps({
            'pid': pid,
            'save': save,
            'dll_sha256': dll_sha256_short(),
            'sim_dll': str(SIM_DLL.resolve()),
            'created_marker': created_marker,
            'orig_ini_saved': bool(ini_overrides and orig_ini is not None),
        }, indent=2), encoding='utf-8')
        if ini_overrides and orig_ini is not None:
            (OUT_ROOT / 'vrport.ini.bak').write_bytes(orig_ini)

        pong = h.dev('ping', timeout=15.0)
        if 'pong' not in pong:
            raise RuntimeError(f'dev_cmd ping failed: {pong!r}')
        return h

    @classmethod
    def attach(cls) -> 'GunplayHarness':
        pid = game_pid()
        sim = Sim(pid=pid, focus_away=True)
        return cls(pid=pid, sim=sim, created_marker=False)

    def close(self, kill_game: bool = False) -> None:
        try:
            self.release_inputs()
            self.sim.restore()
        except Exception:
            pass
        if kill_game:
            stop_game()
            bak = OUT_ROOT / 'vrport.ini.bak'
            if bak.exists():
                INI_FILE.write_bytes(bak.read_bytes())
                bak.unlink(missing_ok=True)
            if self.created_marker:
                DEV_MARKER.unlink(missing_ok=True)
            DEV_FILE.unlink(missing_ok=True)

    # ---- logging & dev_cmd ----

    def log_mark(self) -> int:
        return PORT_LOG.stat().st_size if PORT_LOG.exists() else 0

    def log_since(self, mark: int, pattern: str | None = None) -> list[str]:
        if not PORT_LOG.exists():
            return []
        with open(PORT_LOG, 'rb') as f:
            f.seek(mark)
            lines = f.read().decode('utf-8', 'replace').splitlines()
        if pattern:
            rx = re.compile(pattern)
            lines = [ln for ln in lines if rx.search(ln)]
        return lines

    def dev(self, command: str, timeout: float = 10.0) -> str:
        mark = self.log_mark()
        deadline = time.monotonic() + timeout
        while DEV_FILE.exists() and time.monotonic() < deadline:
            time.sleep(0.02)
        tmp = DEV_FILE.with_suffix('.tmp')
        tmp.write_text(command + '\n', encoding='ascii')
        tmp.replace(DEV_FILE)
        while time.monotonic() < deadline:
            lines = self.log_since(mark, r'\[dev\]')
            if lines:
                idx = lines[-1].find('[dev]')
                return lines[-1][idx + 5:].strip()
            time.sleep(0.025)
        raise TimeoutError(f'No [dev] reply to {command!r}')

    # ---- symbol memory read/write ----

    def sym_addr(self, name: str) -> int:
        if name not in self._symbols:
            from live_symbols import resolve
            self._symbols[name] = int(resolve(self.pid, PLUGIN_DLL, [name])[name], 16)
        return self._symbols[name]

    def read_f32(self, name: str, count: int = 1) -> tuple[float, ...]:
        raw = self.sim._read(self.sym_addr(name), 4 * count)
        return struct.unpack(f'<{count}f', raw)

    def read_i32(self, name: str, count: int = 1) -> tuple[int, ...]:
        raw = self.sim._read(self.sym_addr(name), 4 * count)
        return struct.unpack(f'<{count}i', raw)

    def write_i32(self, name: str, val: int) -> None:
        self.sim._write(self.sym_addr(name), struct.pack('<i', val))

    # ---- high-level pose & input helpers ----

    def release_inputs(self) -> None:
        for side in ('left', 'right'):
            self.sim.grip(side, 0.0)
            self.sim.trigger(side, 0.0)
            self.sim.stick(side, 0.0, 0.0)
            for btn in ('a', 'b', 'stick', 'menu'):
                self.sim.button(side, btn, False)

    def neutral(self, left_handed: bool = False, head_pitch: float = -12.0) -> None:
        self.release_inputs()
        self.sim.head(yaw=0.0, pitch=head_pitch, roll=0.0, pos=(0.0, 1.7, 0.0))
        if self.sim.body_state:
            self.sim.hands_follow_head(False)
            self.sim.body_yaw(0.0)
        mx = -1.0 if left_handed else 1.0
        self.sim.hand('right' if not left_handed else 'left',
                      pos=(0.14 * mx, -0.18, -0.36), ypr=(0.0, 0.0, 0.0), mode='body')
        self.sim.hand('left' if not left_handed else 'right',
                      pos=(-0.22 * mx, -0.26, -0.32), ypr=(0.0, 0.0, 0.0), mode='body')
        time.sleep(0.15)

    def walk(self, seconds: float, forward: float = 1.0, strafe: float = 0.0) -> None:
        self.sim.stick('left', strafe, forward)
        try:
            time.sleep(seconds)
        finally:
            self.sim.stick('left', 0.0, 0.0)

    def fire(self, hand: str = 'right', count: int = 1, hold: float = 0.08, gap: float = 0.25) -> None:
        for i in range(count):
            self.sim.trigger(hand, 1.0)
            time.sleep(hold)
            self.sim.trigger(hand, 0.0)
            if i + 1 < count:
                time.sleep(gap)

    # ---- stereo stills & 60fps video capture ----

    def shot(self, path: Path, eyes: str = 'both', eye_size: int = 0, fmt: str = 'jpg') -> list[str]:
        path.parent.mkdir(parents=True, exist_ok=True)
        return self.sim.shot(str(path), eyes=eyes, eye_size=eye_size, fmt=fmt)

    def record_clip(
        self,
        name: str,
        out_dir: Path,
        action: Callable[['GunplayHarness'], None],
        *,
        eyes: str = 'right',
        eye_size: int = 1280,
        fps: int = 60,
        lead_s: float = 0.25,
        tail_s: float = 0.35,
        extract_fps: float | None = 20.0,
        sheet_cols: int = 4,
        sheet_tiles: int = 16,
        sheet_crop: tuple[float, float, float, float] | None = None,
        send_video: bool = False,
        send_sheet: bool = False,
        caption: str = '',
    ) -> dict:
        out_dir.mkdir(parents=True, exist_ok=True)
        raw_mp4 = out_dir / f'{name}_raw.mp4'
        h264_mp4 = out_dir / f'{name}.mp4'
        raw_mp4.unlink(missing_ok=True)
        h264_mp4.unlink(missing_ok=True)

        self.sim.record_start(str(raw_mp4), eyes=eyes, eye_size=eye_size, fps=fps, codec='hevc', mbps=16)
        try:
            if lead_s > 0:
                time.sleep(lead_s)
            action(self)
            if tail_s > 0:
                time.sleep(tail_s)
        finally:
            self.sim.record_stop(timeout=35)

        transcode_h264(raw_mp4, h264_mp4, crf=18, max_width=eye_size if eyes != 'both' else eye_size * 2)
        raw_mp4.unlink(missing_ok=True)

        result: dict = {
            'name': name,
            'mp4': str(h264_mp4),
            'dll_sha256': dll_sha256_short(),
        }
        if extract_fps:
            fdir = out_dir / f'{name}_frames'
            frames = extract_frames(h264_mp4, fdir, fps=extract_fps)
            result['frames_dir'] = str(fdir)
            result['frame_count'] = len(frames)
            if frames:
                sheet = make_contact_sheet(
                    frames, out_dir / f'{name}_sheet.jpg',
                    cols=sheet_cols, max_tiles=sheet_tiles, crop_norm=sheet_crop,
                    fps_hint=extract_fps,
                    title=f'{name} | dll={result["dll_sha256"]} | {len(frames)}f@{extract_fps:.0f}fps',
                )
                result['sheet'] = str(sheet)
                if send_sheet:
                    tg.photo(sheet, caption or f'{name} contact sheet ({result["dll_sha256"]})')
        if send_video:
            tg.video(h264_mp4, caption or f'{name} ({result["dll_sha256"]})')
        return result


def _cli() -> int:
    ap = argparse.ArgumentParser(description='CyberpunkVRPort gunplay video/test harness')
    sub = ap.add_subparsers(dest='cmd', required=True)
    p_start = sub.add_parser('start')
    p_start.add_argument('--save', default='AutoSave-1')
    p_start.add_argument('--timeout', type=int, default=300)
    sub.add_parser('stop')
    p_smoke = sub.add_parser('smoke')
    p_smoke.add_argument('--save', default='AutoSave-1')
    p_smoke.add_argument('--tg', action='store_true')
    args = ap.parse_args()

    if args.cmd == 'start':
        h = GunplayHarness.launch(save=args.save, timeout=args.timeout)
        print(f'started pid={h.pid} dll={dll_sha256_short()} sim_v={h.sim.version}')
        return 0
    if args.cmd == 'stop':
        try:
            h = GunplayHarness.attach()
            h.close(kill_game=True)
        except Exception:
            stop_game()
            DEV_MARKER.unlink(missing_ok=True)
        print('stopped')
        return 0
    if args.cmd == 'smoke':
        stamp = time.strftime('%Y%m%d-%H%M%S')
        out = OUT_ROOT / f'smoke-{stamp}'
        h = GunplayHarness.launch(save=args.save)
        try:
            h.neutral()
            files = h.shot(out / 'stereo_smoke', eyes='both', eye_size=0, fmt='jpg')
            rec = h.record_clip(
                'smoke_walk', out,
                lambda hh: (hh.walk(0.8, forward=1.0), hh.walk(0.8, forward=-1.0)),
                eyes='right', eye_size=1024, fps=60, extract_fps=10.0,
                send_video=args.tg, send_sheet=False,
                caption=f'[Harness smoke] OpenXR Simulator 60fps capture OK (dll={dll_sha256_short()})',
            )
            print(json.dumps({'shot': files, 'rec': rec}, indent=2))
        finally:
            h.close(kill_game=True)
        return 0
    return 1


if __name__ == '__main__':
    sys.exit(_cli())
