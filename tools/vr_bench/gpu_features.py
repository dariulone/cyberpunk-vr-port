"""GPU FEATURES BENCH: the port's GPU savers -- foveated DLSS, fixed foveated VRS, the hidden-area mask, CAS -- measured
one after another in ONE launch with the head still, each against the same scene.

    py -3.13 -B tools/vr_bench/gpu_features.py --label x [--save AutoSave-4]
        [--variants "off;fdlss:xr_foveated_dlss=2;vrs:xr_vrs=1;ham:xr_hidden_area=1;cas:xr_sharpmix=0.5;off"]
        [--seconds 8] [--settle 6] [--profile-frames 12] [--no-capture]

The port polls config/vrport.ini by its write time, so a variant is a set of ini values written over the run's base
copy of the file (every other line as it was); the file is put back byte for byte when the run ends. Per variant:
  * the frames of a still window (the plugin's frame profiler: interval, GPU frame, render CPU / path, game thread)
    and nvidia-smi's utilisation and SM clock;
  * the GPU time of every render-graph node (CyberpunkVR_SceneGpuFrameRequest, split by eye);
  * the features' own reports (CyberpunkVR_FoveatedReport, CyberpunkVR_FixedVrsReport, CyberpunkVR_HiddenAreaMasked);
  * a capture of both eyes (CyberpunkVR_FramegenCapture: colour at the eye's output size, depth, cameras); one frame's
    raw colour and depth of each eye are kept in <variant>/capture for tools/vr_bench/image_quality.exe, which compares
    two variants' eyes region by region (the centre a foveated mode keeps, its periphery, the boundary between them).

Results: build/vr-bench/<stamp>-gpu-<label>/features.json and summary.md.
"""
import argparse
import datetime
import json
import math
import shutil
import statistics
import subprocess
import time
from pathlib import Path

import vr_bench as vb
import telegram

DEFAULT_VARIANTS = 'off;fdlss:xr_foveated_dlss=2;vrs:xr_vrs=1;ham:xr_hidden_area=1;cas:xr_sharpmix=0.5;off'
IMAGE_QUALITY = vb.HERE / 'image_quality.exe'
REPORTS = ['CyberpunkVR_FoveatedReport', 'CyberpunkVR_FoveatedReportSeq', 'CyberpunkVR_FixedVrsReport',
           'CyberpunkVR_FixedVrsReportSeq', 'CyberpunkVR_HiddenAreaMasked', 'CyberpunkVR_HiddenAreaEnabled',
           'CyberpunkVR_FixedVrsCensus', 'CyberpunkVR_HiddenAreaLog', 'CyberpunkVR_HiddenAreaClearLog',
           'CyberpunkVR_HiddenAreaBarrierLog', 'CyberpunkVR_RateFoveationCounts', 'CyberpunkVR_HiddenAreaSkyResets',
           'CyberpunkVR_HiddenAreaNearResets', 'CyberpunkVR_RateFoveationProbe']
PORT_LOG = vb.PLUGIN_LOG / 'cyberpunkvrport.log'


def parse_variants(text):
    """'off;fdlss:xr_foveated_dlss=2,xr_foveated_width=60' -> [('off', {}), ('fdlss', {...})]"""
    out = []
    for part in text.split(';'):
        part = part.strip()
        if not part:
            continue
        name, _, body = part.partition(':')
        values = {}
        for item in body.split(','):
            if item.strip():
                k, _, v = item.partition('=')
                values[k.strip()] = v.strip()
        out.append((name.strip(), values))
    return out


def ini_with(base_text, values):
    """The base ini with `values` replacing their keys' lines (appended when absent)."""
    lines = base_text.splitlines()
    seen = set()
    for i, line in enumerate(lines):
        k = line.partition('=')[0].strip()
        if k in values:
            lines[i] = f'{k}={values[k]}'
            seen.add(k)
    lines += [f'{k}={v}' for k, v in values.items() if k not in seen]
    return '\n'.join(lines) + '\n'


def write_ini(text):
    """Write the ini so its write time changes (the port compares FILETIMEs)."""
    tmp = vb.INI.with_suffix('.tmp')
    tmp.write_text(text, encoding='utf-8', newline='\n')
    for _ in range(200):
        try:
            tmp.replace(vb.INI)
            return
        except PermissionError:
            time.sleep(0.01)
    raise PermissionError(f'cannot replace {vb.INI}')


def reports(game):
    out = {}
    for body, seq, size in (('CyberpunkVR_FoveatedReport', 'CyberpunkVR_FoveatedReportSeq', 32768),
                            ('CyberpunkVR_FixedVrsReport', 'CyberpunkVR_FixedVrsReportSeq', 1024)):
        try:
            out[body.removeprefix('CyberpunkVR_')] = game.seqlock(body, seq, size)
        except (KeyError, RuntimeError, ValueError, OSError) as error:
            out[body.removeprefix('CyberpunkVR_')] = dict(error=str(error))
    for name, n in (('CyberpunkVR_HiddenAreaMasked', 2), ('CyberpunkVR_HiddenAreaSkyResets', 2),
                    ('CyberpunkVR_HiddenAreaNearResets', 2), ('CyberpunkVR_RateFoveationCounts', 5)):
        try:
            out[name.removeprefix('CyberpunkVR_')] = [game.u64(name, i) for i in range(n)]
        except (KeyError, OSError):
            pass
    try:
        out['HiddenAreaEnabled'] = game.u32('CyberpunkVR_HiddenAreaEnabled')
    except (KeyError, OSError):
        pass
    return out


def window(game, seconds):
    sampler = vb.GpuSampler()
    sampler.start()
    p0 = game.profile_count()
    time.sleep(seconds)
    p1 = game.profile_count()
    gpu = sampler.stop()
    frames = game.profile(p0, p1)
    if not frames:
        return dict(frames=0)

    def med(key):
        return statistics.median(f[key] for f in frames)

    intervals = sorted(f['interval'] for f in frames)
    return dict(frames=len(frames), fps=1000.0 / statistics.mean(intervals), interval=med('interval'),
                p95=intervals[int(0.95 * (len(intervals) - 1))], gpu=med('gpu'), renderCpu=med('renderCpu'),
                renderSpan=med('renderSpan'), game=med('game'), util=gpu.get('utilization'), clock=gpu.get('smClock'))


def capture(game, out_dir, timeout=25):
    """Both eyes of one frame: the plugin's frame capture; frame 1's colour and depth kept, the rest deleted."""
    armed = vb.arm_capture(game)
    deadline = time.monotonic() + timeout
    state = 1
    while time.monotonic() < deadline:
        state = game.i32('CyberpunkVR_FramegenCapture')
        if state in (2, -1):
            break
        time.sleep(0.1)
    game.set32('CyberpunkVR_FramegenCapture', 0)
    if state != 2:
        return dict(error=f'capture state {state}')
    root = vb.PLUGIN_LOG / 'framegen-capture'
    found = [d for d in root.iterdir() if d.is_dir() and d.stat().st_mtime >= armed - 1] if root.exists() else []
    if not found:
        return dict(error='no capture folder')
    raw = max(found, key=lambda d: d.stat().st_mtime)
    out_dir.mkdir(parents=True, exist_ok=True)
    meta = json.loads((raw / 'capture.json').read_text(encoding='utf-8'))
    keep = min(1, len(meta.get('frames', [])) - 1)
    meta['frames'] = [meta['frames'][keep]] if meta.get('frames') else []
    (out_dir / 'capture.json').write_text(json.dumps(meta), encoding='utf-8')
    for eye in (0, 1):
        for kind in ('color', 'depth'):
            src = raw / f'f{keep}_e{eye}_{kind}.raw'
            if src.exists():
                shutil.copy2(src, out_dir / f'f0_e{eye}_{kind}.raw')
    shutil.rmtree(raw, ignore_errors=True)
    return dict(ok=True, dir=str(out_dir))


def compare(a, b, out_dir, region):
    if not IMAGE_QUALITY.exists():
        return dict(error='image_quality.exe is not built (tools/vr_bench/build_image_quality.bat)')
    args = [str(IMAGE_QUALITY), str(a), str(b), str(out_dir)]
    if region:
        args += ['--region', ','.join(str(v) for v in region)]
    r = subprocess.run(args, capture_output=True, text=True, timeout=300)
    try:
        return json.loads(r.stdout)
    except ValueError:
        return dict(error=(r.stderr or r.stdout).strip()[:400])


def diagnostics(game, seconds=2.0):
    """The engine's shading-rate state per node (fixed_vrs census) and the native depth clears and scene-depth barriers
    (the hidden area's logs), over `seconds` of frames."""
    import struct
    start = PORT_LOG.stat().st_size if PORT_LOG.exists() else 0
    out = {}
    game.set32('CyberpunkVR_FixedVrsCensus', 1)
    game.set32('CyberpunkVR_HiddenAreaLog', 1)
    time.sleep(seconds)
    game.set32('CyberpunkVR_FixedVrsCensus', 2)
    game.set32('CyberpunkVR_HiddenAreaLog', 0)
    time.sleep(1.0)
    raw = game.read(game.addr('CyberpunkVR_HiddenAreaClearLog'), 36 * 32)
    clears = []
    for i in range(32):
        node, side, w, h, fmt, flags, depth, count, masked = struct.unpack_from('<IiIIIIfII', raw, 36 * i)
        if count:
            clears.append(dict(node=hex(node), side=side, w=w, h=h, format=fmt, flags=flags, depth=depth, count=count,
                               masked=masked))
    out['clears'] = clears
    raw = game.read(game.addr('CyberpunkVR_HiddenAreaBarrierLog'), 32 * 32)
    barriers = []
    for i in range(32):
        node, side, before, after, sub, flags, count, resets = struct.unpack_from('<IiIIIIII', raw, 32 * i)
        if count:
            barriers.append(dict(node=hex(node), side=side, before=hex(before), after=hex(after), sub=sub, flags=flags,
                                 count=count, resets=resets))
    out['barriers'] = barriers
    lines = []
    try:
        with open(PORT_LOG, 'rb') as f:
            f.seek(start)
            for line in f.read().decode('utf-8', errors='replace').splitlines():
                if '[vrs-census]' in line:
                    lines.append(line.split('[vrs-census]', 1)[1].strip())
    except OSError:
        pass
    out['vrsCensus'] = lines
    return out


def rate_probe(game, timeout=5.0):
    """The engine's rate image before and after the foveation pass (rate_foveation.rs's probe, from the log)."""
    start = PORT_LOG.stat().st_size if PORT_LOG.exists() else 0
    try:
        game.set32('CyberpunkVR_RateFoveationProbe', 1)
    except (KeyError, OSError):
        return None
    deadline = time.monotonic() + timeout
    found = None
    while time.monotonic() < deadline and not found:
        time.sleep(0.25)
        try:
            with open(PORT_LOG, 'rb') as f:
                f.seek(start)
                for line in f.read().decode('utf-8', errors='replace').splitlines():
                    if '[rate-foveation] probe' in line:
                        found = line.split('[rate-foveation] probe', 1)[1].strip()
        except OSError:
            pass
    # then every transition of the image for two seconds (probe 3)
    game.set32('CyberpunkVR_RateFoveationProbe', 3)
    time.sleep(2.0)
    game.set32('CyberpunkVR_RateFoveationProbe', 0)
    barriers = []
    try:
        with open(PORT_LOG, 'rb') as f:
            f.seek(start)
            barriers = [line.split('[rate-foveation] image barrier', 1)[1].strip()
                        for line in f.read().decode('utf-8', errors='replace').splitlines() if '[rate-foveation] image barrier' in line]
    except OSError:
        pass
    return dict(probe=found or 'no probe line', barriers=barriers)


def top_nodes(profile, n=14):
    return [(r['name'], round(r['total'], 3)) for r in profile.get('nodes', [])[:n]]


def render_summary(result):
    m = result['meta']
    lines = [f'gpu features "{m["label"]}" {m["stamp"]} | {m["save"]} | DLL {m["dll"][:12]}',
             'ini: ' + ' '.join(f'{k}={v}' for k, v in sorted(m['ini'].items())), '',
             f'{"variant":10s} {"fps":>6s} {"interval":>8s} {"gpu":>6s} {"util":>5s} {"SM":>5s} {"nodes":>7s}  '
             'changes vs the first off']
    base = next((v for v in result['variants'] if v['name'] == 'off'), None)
    base_nodes = {r['name']: r['total'] for r in (base or {}).get('profile', {}).get('nodes', [])}
    for v in result['variants']:
        w = v.get('window', {})
        total = v.get('profile', {}).get('totals', {}).get('all', 0)
        deltas = []
        for r in v.get('profile', {}).get('nodes', []):
            d = r['total'] - base_nodes.get(r['name'], 0)
            if abs(d) >= 0.05:
                deltas.append((d, r['name']))
        for name, t in base_nodes.items():
            if t >= 0.05 and not any(r['name'] == name for r in v.get('profile', {}).get('nodes', [])):
                deltas.append((-t, name))
        deltas.sort()
        text = ', '.join(f'{n} {d:+.2f}' for d, n in deltas[:6])
        lines.append(f'{v["name"]:10s} {w.get("fps", 0):6.1f} {w.get("interval", 0):8.2f} {w.get("gpu", 0):6.2f} '
                     f'{vb.fmt(w.get("util"), 0):>5s} {vb.fmt(w.get("clock"), 0):>5s} {total:7.2f}  {text}')
    lines.append('')
    for v in result['variants']:
        rep = v.get('reports', {})
        fov = rep.get('FoveatedReport', {})
        vrs = rep.get('FixedVrsReport', {})
        lines.append(f'{v["name"]}: foveated {json.dumps(fov)[:300]}')
        lines.append(f'    vrs {json.dumps(vrs)[:200]}  hidden masked {rep.get("HiddenAreaMasked")} sky {rep.get("HiddenAreaSkyResets")} '
                     f'near {rep.get("HiddenAreaNearResets")}  rate foveation {rep.get("RateFoveationCounts")}')
        if v.get('quality'):
            q = v['quality']
            lines.append('    quality vs off: ' + json.dumps(q.get('summary', q))[:600])
    return '\n'.join(lines) + '\n'


def run(args):
    problems = [p for p in vb.preflight() if not (args.any_dll and 'differs from the build' in p)]
    if problems:
        raise SystemExit('preflight:\n  ' + '\n  '.join(problems))
    variants = parse_variants(args.variants)
    stamp = datetime.datetime.now().strftime('%Y%m%d-%H%M%S')
    out = vb.OUT_ROOT / f'{stamp}-gpu-{args.label}'
    out.mkdir(parents=True, exist_ok=True)
    state = out / 'launch-state.json'
    base_bytes = vb.INI.read_bytes()
    base_text = base_bytes.decode('utf-8', errors='replace')
    (out / 'vrport.ini.base').write_bytes(base_bytes)
    meta = dict(label=args.label, stamp=stamp, save=args.save, dll=vb.sha(vb.DLL), note=args.note,
                variants=[dict(name=n, values=v) for n, v in variants],
                ini=vb.ini_values({'xr_engine_stereo', 'xr_framegen', 'xr_fps_cap', 'xr_foveated_dlss', 'xr_vrs',
                                   'xr_hidden_area', 'xr_sharpmix', 'xr_sharpness'}),
                launcher=vb.ini_values({'width', 'height', 'custom_res'}, vb.PORT / 'config/vrport-launcher.ini'))
    result = dict(meta=meta, variants=[])
    if args.telegram:
        telegram.send(f'gpu features "{args.label}": старт ({args.save}, варианты: '
                      + ', '.join(n for n, _ in variants) + ')')
    settings_original = vb.apply_settings(args.setting)
    game = None
    launched = False
    try:
        vb.live('launch', state, '--timeout', '300', '--save', args.save, timeout=420)
        launched = True
        st = json.loads(state.read_text(encoding='utf-8'))
        if st.get('startup', {}).get('awaitingContinue'):
            vb.live('continue', state, '--timeout', '90', timeout=150)
        pid = json.loads(state.read_text(encoding='utf-8'))['pid']
        meta['pid'] = pid
        game = vb.Game(pid, symbols=vb.SYMBOLS + REPORTS)
        vb.log(f'settling {args.settle_first:.0f} s (streaming)')
        time.sleep(args.settle_first)
        meta['warmUp'] = vb.wait_steady(game)
        if args.diag:
            result['diagnostics'] = diagnostics(game)
            d = result['diagnostics']
            vb.log(f'diagnostics: {len(d["vrsCensus"])} census lines, {len(d["clears"])} depth clears, '
                   f'{len(d["barriers"])} barriers')
            (out / 'diagnostics.json').write_text(json.dumps(d, indent=1), encoding='utf-8')
        for i, (name, values) in enumerate(variants):
            vb.log(f'variant {i}:{name} {values}')
            write_ini(ini_with(base_text, values))
            time.sleep(args.settle)
            v = dict(name=name, values=values)
            v['window'] = window(game, args.seconds)
            w = v['window']
            vb.log(f'  fps {w.get("fps", 0):.1f}  interval {w.get("interval", 0):.2f}  gpu {w.get("gpu", 0):.2f} ms  '
                   f'util {vb.fmt(w.get("util"), 0)}%')
            try:
                v['profile'] = vb.summarize_profiles([vb.scene_profile(game, frames=args.profile_frames, timeout=30)],
                                                     vb.node_names())
                vb.log(f'  nodes {v["profile"]["totals"].get("all", 0):.2f} ms: {top_nodes(v["profile"], 8)}')
            except (TimeoutError, RuntimeError) as error:
                v['profile'] = dict(error=str(error))
            v['reports'] = reports(game)
            if values.get('xr_vrs', '0') != '0' or values.get('xr_hidden_area', '0') != '0':
                v['rateProbe'] = rate_probe(game)
                vb.log(f'  rate probe: {v["rateProbe"]}')
            if args.capture:
                v['capture'] = capture(game, out / f'{i}-{name}' / 'capture')
                if values and args.paired:
                    # its own reference right after it: the scene's light and weather drift over a run
                    write_ini(base_text)
                    time.sleep(args.ref_settle)
                    v['ref'] = capture(game, out / f'{i}-{name}' / 'ref')
            result['variants'].append(v)
            (out / 'features.json').write_text(json.dumps(result), encoding='utf-8')
    finally:
        write_ini(base_text)
        if vb.INI.read_bytes() != base_bytes:
            vb.INI.write_bytes(base_bytes)
        if game:
            game.close()
        if launched or state.exists():
            try:
                vb.live('close', state, timeout=120)
            except Exception as error:
                vb.log(f'close failed: {error}')
        vb.restore_settings(settings_original)
        (out / 'features.json').write_text(json.dumps(result), encoding='utf-8')
    # image quality of each variant against the first 'off' (after the game is closed: no GPU or CPU contention)
    first = next((i for i, v in enumerate(result['variants']) if v['name'] == 'off' and v.get('capture', {}).get('ok')),
                 None)
    if first is not None or any(v.get('ref', {}).get('ok') for v in result['variants']):
        base_vals = vb.ini_values(set(_FOVEATED_MODE_KEYS) | set(_FOVEATED_REGION_KEYS), out / 'vrport.ini.base')
        for i, v in enumerate(result['variants']):
            if i == first or not v.get('capture', {}).get('ok'):
                continue
            if v.get('ref', {}).get('ok'):
                a = out / f'{i}-{v["name"]}' / 'ref'
            elif first is not None:
                a = out / f'{first}-off' / 'capture'
            else:
                continue
            region = resolve_foveated_region(base_vals, v['values'])
            v['quality'] = compare(a, out / f'{i}-{v["name"]}' / 'capture', out / f'{i}-{v["name"]}' / 'quality', region)
        (out / 'features.json').write_text(json.dumps(result), encoding='utf-8')
    summary = render_summary(result)
    (out / 'summary.md').write_text(summary, encoding='utf-8')
    print(summary)
    vb.log(f'results: {out}')
    if args.telegram:
        telegram.send(summary[:4000])
    return out


_FOVEATED_MODE_KEYS = (
    'xr_foveated_dlss', 'xr_foveated_fsr', 'xr_vrs', 'xr_foveated_lighting',
    'xr_foveated_ao', 'xr_foveated_ssr', 'xr_foveated_lights_vrs', 'xr_foveated_light_buffers',
    'xr_foveated_fog', 'xr_foveated_rt_filter', 'xr_foveated_rt_trace',
)
_FOVEATED_REGION_KEYS = (
    'xr_foveated_width', 'xr_foveated_height', 'xr_foveated_edges',
    'xr_foveated_center_x', 'xr_foveated_center_y',
    'xr_foveated_offset_x', 'xr_foveated_offset_y',
    'xr_vrs_width', 'xr_vrs_height', 'xr_vrs_offset_x', 'xr_vrs_offset_y',
)


def resolve_foveated_region(base_vals, variant_vals):
    """Mirror foveated.rs's unified region + legacy xr_vrs_* / xr_foveated_edges / xr_foveated_offset_y migration."""
    eff = {**base_vals, **variant_vals}
    def as_opt_int(k):
        if k not in eff:
            return None
        try:
            v = float(eff[k])
            return int(v) if math.isfinite(v) else None
        except (TypeError, ValueError):
            return None
    def as_int(k):
        v = as_opt_int(k)
        return 0 if v is None else v
    dlss_on = as_int('xr_foveated_dlss') > 0
    fsr_on = as_int('xr_foveated_fsr') > 0
    vrs_on = as_int('xr_vrs') > 0
    fl_preset = max(0, min(2, as_int('xr_foveated_lighting')))
    fl_base = {1: (2, 1, 1, 2, 1, 1, 1), 2: (3, 2, 1, 3, 2, 2, 2)}.get(fl_preset, (0, 0, 0, 0, 0, 0, 0))
    fl_keys = (
        'xr_foveated_ao', 'xr_foveated_ssr', 'xr_foveated_lights_vrs', 'xr_foveated_light_buffers',
        'xr_foveated_fog', 'xr_foveated_rt_filter', 'xr_foveated_rt_trace',
    )
    fl_active = any(((ov > 0) if (ov := as_opt_int(k)) is not None else b > 0) for k, b in zip(fl_keys, fl_base))
    if not (dlss_on or fsr_on or vrs_on or fl_active):
        return None
    def as_float(k):
        try:
            v = float(eff[k])
            return v if math.isfinite(v) else None
        except (KeyError, TypeError, ValueError):
            return None
    w = as_float('xr_foveated_width')
    h = as_float('xr_foveated_height')
    edges = as_float('xr_foveated_edges')
    if edges is not None:
        size = 100.0 - 2.0 * max(0.0, min(40.0, edges))
        if w is None:
            w = size
        if h is None:
            h = size
    ox = as_float('xr_foveated_center_x')
    oy = as_float('xr_foveated_center_y')
    if ox is None:
        ox = as_float('xr_foveated_offset_x')
    if oy is None:
        old_y = as_float('xr_foveated_offset_y')
        oy = None if old_y is None else (old_y - (-10.0))
    w = 70.0 if w is None else max(20.0, min(100.0, w))
    h = 65.0 if h is None else max(20.0, min(100.0, h))
    ox = 0.0 if ox is None else max(-25.0, min(25.0, ox))
    oy = 0.0 if oy is None else max(-25.0, min(25.0, oy))
    if vrs_on and not dlss_on and not fsr_on and (w == 70.0 and h == 65.0 and ox == 0.0 and oy == 0.0):
        vw, vh = as_float('xr_vrs_width'), as_float('xr_vrs_height')
        vx, vy = as_float('xr_vrs_offset_x'), as_float('xr_vrs_offset_y')
        if vw is not None:
            w = max(20.0, min(100.0, vw))
        if vh is not None:
            h = max(20.0, min(100.0, vh))
        if vx is not None:
            ox = max(-25.0, min(25.0, vx))
        if vy is not None:
            oy = max(-25.0, min(25.0, vy))
    return [w, h, ox, oy]


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--label', required=True)
    p.add_argument('--save', default='AutoSave-4')
    p.add_argument('--variants', default=DEFAULT_VARIANTS)
    p.add_argument('--seconds', type=float, default=8.0)
    p.add_argument('--settle', type=float, default=6.0, help='seconds after a variant is written (debounce, rebuilds)')
    p.add_argument('--settle-first', type=float, default=12.0)
    p.add_argument('--profile-frames', type=int, default=12)
    p.add_argument('--no-capture', dest='capture', action='store_false')
    p.add_argument('--no-paired', dest='paired', action='store_false',
                   help='no reference capture with the savers off right after each variant')
    p.add_argument('--ref-settle', type=float, default=4.0)
    p.add_argument('--diag', action='store_true', help="the engine's shading-rate census and depth clears first")
    p.add_argument('--setting', action='append', default=[], help='game setting for this launch, Name=Value')
    p.add_argument('--note', default='')
    p.add_argument('--any-dll', action='store_true')
    p.add_argument('--no-telegram', dest='telegram', action='store_false')
    run(p.parse_args())


if __name__ == '__main__':
    main()
