"""Hidden-area patches for engine stereo: one side-by-side frame, a visible ellipse per eye.

The HAM1 recipes (ham_shaders.py) test one ellipse about the view's NDC centre, which is wrong for two eyes side by
side, so shader_patches.rs never binds them under engine stereo. These recipes are built on top of the engine-stereo
twins that are bound there, and test the pixel against its own eye's ellipse in that eye's NDC:

    x, y = the pixel's NDC in its own eye's half, y down;  right = the pixel lies in the right half
    a = x < 0 ? (right ? AL1 : AL0) : (right ? AR1 : AR0),  b likewise from BU/BD
    visible = a*x*x + b*y*y <= 1   or the shader's own side-by-side mode is off

Eight float placeholders in [1, 2), P = 1 + A/8, rewritten in place by the plugin (dxil_patch.rs) with each eye's
published ellipse. Output: <original FNV-1a>.dxil = signed container + 'HAM2', u32 count (8), u32 bit offset per
placeholder, in a subfolder named after the twin set the recipe was built on:

    asym_ao_es          DrawConeAO cone traces: AO 1, straight bent normal (the HAM1 value)
    asym_ssr_es         SSR traces: zero colour and confidence, the trace's own rough-surface exit
    stereo_light_merge  RenderLightBuffers tiled lights: no light (0, 0, 0, 1)
    stereo_merge        RenderLightsIntegrate ambient: the shader's own early return (outputs stay the zeros it
    stereo_ambient_eye  stores first)

  py -3.14 -B ham_es_shaders.py --base build/wave1-shaders --out build/wave3-shaders/hidden_area_es
"""
import argparse
import re
import struct
import sys
import tempfile
from pathlib import Path

import dxil_container as dc
import ham_shaders as ham

# AL0, AR0, BU0, BD0 (left eye), AL1, AR1, BU1, BD1 (right eye); none of HAM1's
PLACEHOLDERS = (1.1123457, 1.2234571, 1.3345712, 1.4456123, 1.5567234, 1.6678345, 1.7789456, 1.8891567)
lit = ham.lit
F = '%dx.types.CBufRet.f32'
I = '%dx.types.CBufRet.i32'


def visible(p, x, y, right, on):
    """IR defining %{p}vis (i1): the pixel inside its eye's ellipse, or the side-by-side mode off."""
    P = [lit(v) for v in PLACEHOLDERS]
    return [
        f'  {p}xx = fmul fast float {x}, {x}',
        f'  {p}yy = fmul fast float {y}, {y}',
        f'  {p}xn = fcmp fast olt float {x}, 0.000000e+00',
        f'  {p}yn = fcmp fast olt float {y}, 0.000000e+00',
        f'  {p}pa0 = select i1 {p}xn, float {P[0]}, float {P[1]}',
        f'  {p}pa1 = select i1 {p}xn, float {P[4]}, float {P[5]}',
        f'  {p}pb0 = select i1 {p}yn, float {P[2]}, float {P[3]}',
        f'  {p}pb1 = select i1 {p}yn, float {P[6]}, float {P[7]}',
        f'  {p}pa = select i1 {right}, float {p}pa1, float {p}pa0',
        f'  {p}pb = select i1 {right}, float {p}pb1, float {p}pb0',
        f'  {p}a0 = fadd fast float {p}pa, -1.000000e+00',
        f'  {p}b0 = fadd fast float {p}pb, -1.000000e+00',
        f'  {p}a = fmul fast float {p}a0, 8.000000e+00',
        f'  {p}b = fmul fast float {p}b0, 8.000000e+00',
        f'  {p}ax = fmul fast float {p}a, {p}xx',
        f'  {p}by = fmul fast float {p}b, {p}yy',
        f'  {p}d = fadd fast float {p}ax, {p}by',
        f'  {p}in = fcmp fast ole float {p}d, 1.000000e+00',
        f'  {p}off = xor i1 {on}, true',
        f'  {p}vis = or i1 {p}in, {p}off',
    ]


LABEL = re.compile(r'(?m)^(?:; <label>:(\d+)|([A-Za-z_.$][\w.$]*):)')


def skip_after(ir, anchor, prelude, skip):
    """ham_shaders.skip_after for numbered and named blocks: split the block holding the line `anchor` right after
    it; visible pixels run the rest, hidden ones run `skip`. Every return goes through one exit block."""
    start, end = ham.function_body(ir)
    body = ir[start:end]
    if body.count(anchor) != 1:
        raise ValueError('anchor not found once: ' + anchor.strip()[:100])
    at = body.find(anchor)
    labels = list(LABEL.finditer(body[:at]))
    block = '%' + ((labels[-1].group(1) or labels[-1].group(2)) if labels else '0')
    body = body.replace('\n  ret void', '\n  br label %ham.exit')
    body = re.sub(r'(?m)^(  %\S+ = phi .*)$',
                  lambda m: re.sub(re.escape(block) + r' \]', '%ham.body ]', m.group(1)), body)
    body = body.replace(anchor, anchor + '\n'.join(
        list(prelude) + visible('%ham.', '%ham.nx', '%ham.ny', '%ham.right', '%ham.on') +
        ['  br i1 %ham.vis, label %ham.body, label %ham.skip', '', 'ham.skip:'] + list(skip) +
        ['  br label %ham.exit', '', 'ham.body:']) + '\n', 1)
    return ir[:start] + body + '\n\nham.exit:\n  ret void' + ir[end:]


def cbv(ir, register):
    found = re.findall(r'(?m)^  (%\d+) = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 2, i32 \d+, '
                       r'i32 ' + str(register) + r', i1 false\)', ir)
    if len(found) != 1:
        raise ValueError('b%d handle: %d' % (register, len(found)))
    return found[0]


def line_of(ir, name):
    m = re.search(r'(?m)^  ' + re.escape(name) + r' = .*\n', ir)
    if not m:
        raise ValueError('no definition of ' + name)
    return m.group(0)


# ---- recipes -------------------------------------------------------------------------------------------------------

def cone_ao(ir):
    """asym_ao_es cone trace. Its two-halves mode (b3 row 14.y) folds the thread to x' = 2 tid mod W, so the first
    two -1 adds are the eye's own NDC (y down); the twin's asym.ao.left / asym.ao.hon give the half and the mode."""
    for name in ('%asym.ao.left', '%asym.ao.hon'):
        line_of(ir, name)
    x, y, anchor = ham.pixel_ndc(ir)
    store = re.findall(r'(?m)^  call void @dx\.op\.textureStore\.f32\(i32 67, %dx\.types\.Handle (%\d+), i32 (%\d+), '
                       r'i32 (%\d+), i32 undef, float %[\w.]+, float %[\w.]+, float %[\w.]+, float %[\w.]+, i8 15\)', ir)
    if len(store) != 1:
        raise ValueError('expected the one AO store, found %d' % len(store))
    handle, px, py = store[0]
    prelude = [f'  %ham.nx = fadd fast float {x}, 0.000000e+00',
               f'  %ham.ny = fadd fast float {y}, 0.000000e+00',
               '  %ham.right = xor i1 %asym.ao.left, true',
               '  %ham.on = and i1 %asym.ao.hon, true']
    skip = ['  call void @dx.op.textureStore.f32(i32 67, %%dx.types.Handle %s, i32 %s, i32 %s, i32 undef, '
            'float 5.000000e-01, float 5.000000e-01, float 1.000000e+00, float 1.000000e+00, i8 15)' % (handle, px, py)]
    return skip_after(ir, anchor, prelude, skip)


def ssr_trace(ir):
    """asym_ssr_es trace. b0 row 32.x on folds x >= W/2 (W = a b6 row's .x) to 2 (x - W/2), and the first two -1
    adds are the eye's NDC (y down). Hidden pixels get the trace's own rough-surface exit: zero to every target."""
    b0, b6 = cbv(ir, 0), cbv(ir, 6)
    mode = re.search(r'(?m)^  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, '
                     r'%dx\.types\.Handle ' + re.escape(b0) + r', i32 32\)[^\n]*\n  (%\d+) = extractvalue '
                     r'%dx\.types\.CBufRet\.i32 \1, 0\n', ir)
    if not mode:
        raise ValueError('no two-halves mode (b0 row 32.x)')
    half = re.search(r'(?m)^  (%\d+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, '
                     r'%dx\.types\.Handle ' + re.escape(b6) + r', i32 (\d+)\)[^\n]*\n  (%\d+) = extractvalue '
                     r'%dx\.types\.CBufRet\.f32 \1, 0\n  (%\d+) = fmul fast float \3, 5\.000000e-01\n'
                     r'  %\d+ = fcmp fast oge float (%\d+), \4\n', ir)
    if not half:
        raise ValueError('no fold of x')
    x, y, anchor = ham.pixel_ndc(ir)
    zeros = sorted(set(re.findall(r'(?m)^  call void @dx\.op\.textureStore\.f32\(i32 67, %dx\.types\.Handle %\d+, '
                                  r'i32 %\d+, i32 %\d+, i32 undef, float 0\.000000e\+00, float 0\.000000e\+00, '
                                  r'float 0\.000000e\+00, float 0\.000000e\+00, i8 15\)', ir)))
    targets = set(re.findall(r'@dx\.op\.textureStore\.f32\(i32 67, %dx\.types\.Handle (%\d+),', ir))
    if not zeros or {re.search(r'Handle (%\d+)', z).group(1) for z in zeros} != targets:
        raise ValueError('the zero exit does not cover every target (%d stores)' % len(zeros))
    prelude = [f'  %ham.nx = fadd fast float {x}, 0.000000e+00',
               f'  %ham.ny = fadd fast float {y}, 0.000000e+00',
               f'  %ham.on = icmp ne i32 {mode.group(2)}, 0',
               f'  %ham.wl = call {F} @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {b6}, i32 {half.group(2)})',
               '  %ham.w = extractvalue %dx.types.CBufRet.f32 %ham.wl, 0',
               '  %ham.half = fmul fast float %ham.w, 5.000000e-01',
               f'  %ham.right = fcmp fast oge float {half.group(5)}, %ham.half']
    return skip_after(ir, anchor, prelude, ['  ' + z for z in zeros])


def tiled_light(ir):
    """stereo_light_merge twin (RenderLightBuffers). After its one group barrier and the right dispatch's exit, each
    pixel (x, y) of the side-by-side frame is lit with its own eye (lm0.e: 0 mono, 1 left, 2 right). The eye's NDC:
    left half [0, leftWidth), right half [leftWidth, W); y over H (b0 row 2.xy). Hidden pixels get no light, stored as
    the shader stores light (alpha 1)."""
    if ir.count('call void @dx.op.barrier(') != 1:
        raise ValueError('expected one barrier')
    b0 = cbv(ir, 0)
    for name in ('%lm0.w', '%lm0.e'):
        line_of(ir, name)
    anchor = line_of(ir, '%lm0.e')
    go = ir.index('\nlm.go:')
    load = re.compile(r'(?m)^  %\d+ = call %dx\.types\.ResRet\.f32 @dx\.op\.textureLoad\.f32\(i32 66, %dx\.types\.Handle '
                      r'%\d+, i32 0, i32 (%\d+), i32 (%\d+), ').search(ir, go)
    if not load or load.start() > ir.index(anchor):
        raise ValueError('no pixel load before the eye')
    px, py = load.groups()
    stores = re.findall(r'(?m)^  call void @dx\.op\.textureStore\.f32\(i32 67, %dx\.types\.Handle (%\d+), i32 (%[\w.]+), '
                        r'i32 (%[\w.]+), i32 undef, float [^,]+, float [^,]+, float [^,]+, float ([^,]+), i8 15\)', ir)
    has_fov = '%fov.t0 =' in ir and '%fov.t2 =' in ir
    allowed = {(px, py)} | ({('%fov.x1', py), (px, '%fov.y1'), ('%fov.x1', '%fov.y1')} if has_fov else set())
    if not stores or any((s[1], s[2]) not in allowed for s in stores):
        raise ValueError('stores not at the pixel (%d)' % len(stores))
    targets = []
    for handle in sorted({s[0] for s in stores}):
        alphas = {s[3] for s in stores if s[0] == handle}
        alpha = alphas.pop() if len(alphas) == 1 else '%'
        if alpha.startswith('%'):
            alpha = '0.000000e+00'
        targets.append((handle, alpha))
    def zero_stores(cx, cy):
        return ['  call void @dx.op.textureStore.f32(i32 67, %%dx.types.Handle %s, i32 %s, i32 %s, i32 undef, '
                'float 0.000000e+00, float 0.000000e+00, float 0.000000e+00, float %s, i8 15)' % (h, cx, cy, a)
                for h, a in targets]
    skip = zero_stores(px, py)
    if has_fov:
        skip += (
            ['  br i1 %fov.t0, label %ham.exit, label %ham.skip1', '', 'ham.skip1:',
             f'  %ham.x1 = add i32 {px}, 1']
            + zero_stores('%ham.x1', py)
            + ['  br i1 %fov.t2, label %ham.skip2, label %ham.exit', '', 'ham.skip2:',
               f'  %ham.y1 = add i32 {py}, 1']
            + zero_stores(px, '%ham.y1')
            + zero_stores('%ham.x1', '%ham.y1')
        )
    prelude = [
        f'  %ham.l2 = call {F} @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {b0}, i32 2)',
        '  %ham.W = extractvalue %dx.types.CBufRet.f32 %ham.l2, 0',
        '  %ham.H = extractvalue %dx.types.CBufRet.f32 %ham.l2, 1',
        '  %ham.on = icmp ne i32 %lm0.e, 0',
        '  %ham.right = icmp eq i32 %lm0.e, 2',
        f'  %ham.xf = uitofp i32 {px} to float',
        f'  %ham.yf = uitofp i32 {py} to float',
        '  %ham.lw = uitofp i32 %lm0.w to float',
        '  %ham.rw = fsub fast float %ham.W, %ham.lw',
        '  %ham.x0 = select i1 %ham.right, float %ham.lw, float 0.000000e+00',
        '  %ham.ew = select i1 %ham.right, float %ham.rw, float %ham.lw',
        '  %ham.xl = fsub fast float %ham.xf, %ham.x0',
        '  %ham.xc = fadd fast float %ham.xl, 5.000000e-01',
        '  %ham.xu = fdiv fast float %ham.xc, %ham.ew',
        '  %ham.x2 = fmul fast float %ham.xu, 2.000000e+00',
        '  %ham.nx = fadd fast float %ham.x2, -1.000000e+00',
        '  %ham.yc = fadd fast float %ham.yf, 5.000000e-01',
        '  %ham.yu = fdiv fast float %ham.yc, %ham.H',
        '  %ham.y2 = fmul fast float %ham.yu, 2.000000e+00',
        '  %ham.ny = fadd fast float %ham.y2, -1.000000e+00',
    ]
    return skip_after(ir, anchor, prelude, skip)


def ambient(ir):
    """stereo_merge / stereo_ambient_eye ambient pass (RenderLightsIntegrate, one draw per eye over its half). The
    shader stores 0 to every output first and returns early with them for pixels it has nothing for; hidden pixels
    take that return. The pixel's half: x >= W/2 with W = b0 row 3.x (the shader's own fold, under b0 row 32.x);
    eye NDC x = (x - half + 0.5) / (W/2) * 2 - 1, y = (y + 0.5) / H * 2 - 1 with 1/H = b0 row 2.w."""
    b0 = cbv(ir, 0)
    pos = re.search(r'(?m)^!\d+ = !\{i32 (\d+), !"SV_Position"', ir)
    if not pos:
        raise ValueError('no SV_Position')
    sv = pos.group(1)
    xs = re.findall(r'(?m)^  (%\d+) = call float @dx\.op\.loadInput\.f32\(i32 4, i32 ' + sv + r', i32 0, i8 0, i32 undef\)', ir)
    ys = re.findall(r'(?m)^  (%\d+) = call float @dx\.op\.loadInput\.f32\(i32 4, i32 ' + sv + r', i32 0, i8 1, i32 undef\)', ir)
    if len(xs) != 1 or len(ys) != 1:
        raise ValueError('SV_Position x/y loads: %d/%d' % (len(xs), len(ys)))
    mode = re.search(r'(?m)^  %\d+ = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, '
                     r'%dx\.types\.Handle ' + re.escape(b0) + r', i32 32\)[^\n]*\n  (%\d+) = extractvalue '
                     r'%dx\.types\.CBufRet\.i32 %\d+, 0\n  (%\d+) = icmp eq i32 \1, 0\n', ir)
    if not mode:
        raise ValueError('no two-halves mode test (b0 row 32.x)')
    start, end = ham.function_body(ir)
    entry = ir[start:ir.index(mode.group(0))]
    if LABEL.search(entry):
        raise ValueError('the mode test is not in the entry block')
    every = set(re.findall(r'@dx\.op\.storeOutput\.f32\(i32 5, (i32 \d+, i32 \d+, i8 \d+),', ir[start:end]))
    zeroed = set(re.findall(r'@dx\.op\.storeOutput\.f32\(i32 5, (i32 \d+, i32 \d+, i8 \d+), float 0\.000000e\+00\)', entry))
    if not every or every != zeroed:
        raise ValueError('outputs not all zeroed first (%d of %d)' % (len(zeroed), len(every)))
    anchor = mode.group(0).split('\n')[2] + '\n'
    prelude = [
        f'  %ham.on = icmp ne i32 {mode.group(1)}, 0',
        f'  %ham.l2 = call {F} @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {b0}, i32 2)',
        '  %ham.ih = extractvalue %dx.types.CBufRet.f32 %ham.l2, 3',
        f'  %ham.l3 = call {F} @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {b0}, i32 3)',
        '  %ham.W = extractvalue %dx.types.CBufRet.f32 %ham.l3, 0',
        '  %ham.half = fmul fast float %ham.W, 5.000000e-01',
        f'  %ham.xi = fptoui float {xs[0]} to i32',
        f'  %ham.yi = fptoui float {ys[0]} to i32',
        '  %ham.xf = uitofp i32 %ham.xi to float',
        '  %ham.yf = uitofp i32 %ham.yi to float',
        '  %ham.right = fcmp fast oge float %ham.xf, %ham.half',
        '  %ham.x0 = select i1 %ham.right, float %ham.half, float 0.000000e+00',
        '  %ham.xl = fsub fast float %ham.xf, %ham.x0',
        '  %ham.xc = fadd fast float %ham.xl, 5.000000e-01',
        '  %ham.xu = fdiv fast float %ham.xc, %ham.half',
        '  %ham.x2 = fmul fast float %ham.xu, 2.000000e+00',
        '  %ham.nx = fadd fast float %ham.x2, -1.000000e+00',
        '  %ham.yc = fadd fast float %ham.yf, 5.000000e-01',
        '  %ham.yu = fmul fast float %ham.yc, %ham.ih',
        '  %ham.y2 = fmul fast float %ham.yu, 2.000000e+00',
        '  %ham.ny = fadd fast float %ham.y2, -1.000000e+00',
    ]
    return skip_after(ir, anchor, prelude, [])


# twin set the recipe is built on -> recipe; None: every file in the set
SETS = {
    'asym_ao_es': cone_ao,
    'asym_ssr_es': ssr_trace,
    'stereo_light_merge': tiled_light,
    'stereo_merge': ambient,
    'stereo_ambient_eye': ambient,
}


def build(base, recipe):
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        container = ham.assemble(recipe(ham.disassemble(base, work)), work)
    if dc.dxil_hash(container) != container[4:20]:
        raise RuntimeError('validator output hash mismatch')
    offsets = []
    for value in PLACEHOLDERS:
        found = dc.find_bits(container, dc.float_pattern(value))
        if len(found) != 1:
            raise RuntimeError('placeholder %r found %d times' % (value, len(found)))
        offsets += found
    return container + b'HAM2' + struct.pack('<I%dI' % len(offsets), len(offsets), *offsets)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--base', type=Path, required=True, help='folder holding the twin sets (one subfolder each)')
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--skip', type=Path, help='a set whose keys are left out of stereo_merge (the light twins)')
    args = parser.parse_args()
    skip_dir = args.skip if args.skip is not None else (args.base / 'stereo_light_merge')
    light = {p.name for p in skip_dir.glob('*.dxil')} if skip_dir.is_dir() else set()
    ok = failed = skipped = 0
    for folder, recipe in SETS.items():
        out = args.out / folder
        for source in sorted((args.base / folder).glob('*.dxil')):
            if folder == 'stereo_merge' and source.name in light:
                continue
            try:
                patched = build(source.read_bytes(), recipe)
            except ValueError as error:
                print('SKIP %s/%s: %s' % (folder, source.name, error))
                skipped += 1
                continue
            except Exception as error:
                print('FAIL %s/%s: %s' % (folder, source.name, str(error)[-1500:]))
                failed += 1
                continue
            out.mkdir(parents=True, exist_ok=True)
            (out / source.name).write_bytes(patched)
            print('OK   %s/%s (%d bytes)' % (folder, source.name, len(patched)))
            ok += 1
    print('built %d, skipped %d, failed %d' % (ok, skipped, failed))
    return 1 if failed else 0


if __name__ == '__main__':
    sys.exit(main())
