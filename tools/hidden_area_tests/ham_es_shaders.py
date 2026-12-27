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


def visible(p, x, y, right, on, margin=1.0):
    """IR defining %{p}vis (i1): the pixel inside its eye's ellipse (scaled by `margin`), or side-by-side mode off."""
    P = [lit(v) for v in PLACEHOLDERS]
    thresh = '1.000000e+00' if margin == 1.0 else lit(margin)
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
        f'  {p}in = fcmp fast ole float {p}d, {thresh}',
        f'  {p}off = xor i1 {on}, true',
        f'  {p}vis = or i1 {p}in, {p}off',
    ]


LABEL = re.compile(r'(?m)^(?:; <label>:(\d+)|([A-Za-z_.$][\w.$]*):)')


def skip_after(ir, anchor, prelude, skip, margin=1.0):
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
        list(prelude) + visible('%ham.', '%ham.nx', '%ham.ny', '%ham.right', '%ham.on', margin=margin) +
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
    """asym_ao_es / asym_ao_es_fov cone trace. Its two-halves mode (b3 row 14.y) folds the thread to x' = 2 tid mod W,
    so the first two -1 adds are the eye's own NDC (y down); the twin's asym.ao.left / asym.ao.hon give the half and mode.
    On cone_ao_opt twins this anchor sits right before the t1 sky check, skipping all texture loads on hidden pixels."""
    for name in ('%asym.ao.left', '%asym.ao.hon'):
        line_of(ir, name)
    start, end = ham.function_body(ir)
    found = list(re.finditer(r'(?m)^  (%[\w.]+) = fadd fast float %[\w.]+, -1\.000000e\+00$', ir[start:end]))
    if len(found) < 2 or ir[start:end].count('\n', found[0].end(), found[1].start()) != 1:
        raise ValueError('the pixel NDC pair is not the first two -1 adds')
    x, y, anchor = found[0].group(1), found[1].group(1), found[1].group(0) + '\n'
    stores = sorted(set(re.findall(
        r'(?m)^  call void @dx\.op\.textureStore\.f32\(i32 67, %dx\.types\.Handle (%[\w.]+), i32 (%[\w.]+), '
        r'i32 (%[\w.]+), i32 undef,', ir)))
    if len(stores) != 1:
        raise ValueError('expected one AO store target, found %d' % len(stores))
    handle, px, py = stores[0]
    prelude = [f'  %ham.nx = fadd fast float {x}, 0.000000e+00',
               f'  %ham.ny = fadd fast float {y}, 0.000000e+00',
               '  %ham.right = xor i1 %asym.ao.left, true',
               '  %ham.on = and i1 %asym.ao.hon, true']
    skip = ['  call void @dx.op.textureStore.f32(i32 67, %%dx.types.Handle %s, i32 %s, i32 %s, i32 undef, '
            'float 5.000000e-01, float 5.000000e-01, float 1.000000e+00, float 1.000000e+00, i8 15)' % (handle, px, py)]
    return skip_after(ir, anchor, prelude, skip)


def ao_aux(ir):
    """asym_ao auxiliary compute passes (Pass 3 spatial blur 65e542c0 with conservative margin=1.04,
    Pass 5 full-res bilateral upsample 4cbc6266 with exact margin=1.0). Skips Pass 1 downsample,
    Temporal blend, and mono cone traces."""
    if 'p3.sky_exit:' in ir:
        # Pass 3 spatial blur (65e542c0): %v7/%v8=tid, %v17/%v18=invW/invH, %v23=(two_halves==0)
        anchor = '  %v32 = fmul fast float %v31, %v17\n'
        prelude = [
            '  %ham.on = xor i1 %v23, true',
            '  %ham.xf = uitofp i32 %v7 to float',
            '  %ham.yf = uitofp i32 %v8 to float',
            '  %ham.xc = fadd fast float %ham.xf, 5.000000e-01',
            '  %ham.yc = fadd fast float %ham.yf, 5.000000e-01',
            '  %ham.u = fmul fast float %ham.xc, %v17',
            '  %ham.v = fmul fast float %ham.yc, %v18',
            '  %ham.right = fcmp fast oge float %ham.u, 5.000000e-01',
            '  %ham.u2 = fmul fast float %ham.u, 2.000000e+00',
            '  %ham.ur = fadd fast float %ham.u2, -1.000000e+00',
            '  %ham.eu = select i1 %ham.right, float %ham.ur, float %ham.u2',
            '  %ham.x2 = fmul fast float %ham.eu, 2.000000e+00',
            '  %ham.y2 = fmul fast float %ham.v, 2.000000e+00',
            '  %ham.nx = fadd fast float %ham.x2, -1.000000e+00',
            '  %ham.ny = fadd fast float %ham.y2, -1.000000e+00',
        ]
        skip = ['  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %v1, i32 %v7, i32 %v8, i32 undef, '
                'float 5.000000e-01, float 5.000000e-01, float 1.000000e+00, float 1.000000e+00, i8 15)']
        return skip_after(ir, anchor, prelude, skip, margin=1.04)
    if '%p5.rcp =' in ir:
        # Pass 5 full-res bilateral upsample (4cbc6266): %v8/%v9=tid, %v10=cb3[14], %v26/%v27=full-res (u, v)
        anchor = '  %v27 = fmul fast float %v18, %v25\n'
        prelude = [
            '  %ham.h = extractvalue %dx.types.CBufRet.i32 %v10, 1',
            '  %ham.on = icmp ne i32 %ham.h, 0',
            '  %ham.right = fcmp fast oge float %v26, 5.000000e-01',
            '  %ham.u2 = fmul fast float %v26, 2.000000e+00',
            '  %ham.ur = fadd fast float %ham.u2, -1.000000e+00',
            '  %ham.eu = select i1 %ham.right, float %ham.ur, float %ham.u2',
            '  %ham.x2 = fmul fast float %ham.eu, 2.000000e+00',
            '  %ham.y2 = fmul fast float %v27, 2.000000e+00',
            '  %ham.nx = fadd fast float %ham.x2, -1.000000e+00',
            '  %ham.ny = fadd fast float %ham.y2, -1.000000e+00',
        ]
        skip = ['  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %v1, i32 %v8, i32 %v9, i32 undef, '
                'float 5.000000e-01, float 5.000000e-01, float 1.000000e+00, float 1.000000e+00, i8 15)']
        return skip_after(ir, anchor, prelude, skip, margin=1.0)
    raise ValueError('not an asym_ao Pass 3/5 auxiliary shader')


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


def ssr_classifier(ir):
    """asym_ssr tile classifier (8x8 lanes covering a 32x32 tile at 4-px stride). Lanes outside a conservative
    ellipse (d <= 1.04, ~20 px safety halo around the visible lens mask) skip the G-buffer loads and 16-step coarse
    raymarch and jump straight to the gRayInfluences=0 reduction join, routing 100%-hidden 32x32 tiles to EmptyTileFill
    instead of the heavy trace dispatch."""
    if 'gRayInfluences' not in ir:
        raise ValueError('not SSR tile classifier')
    b0, b6 = cbv(ir, 0), cbv(ir, 6)
    flags = re.search(
        r'(?m)^  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle '
        + re.escape(b0) + r', i32 32\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \1, 0\n'
        r'  (%\d+) = icmp ne i32 \2, 0\n'
        r'  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle '
        + re.escape(b6) + r', i32 40\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \4, 3\n'
        r'  (%\d+) = icmp eq i32 \5, 2$',
        ir,
    )
    if not flags:
        raise ValueError('no two-halves / right-eye flags in classifier')
    on_var, right_var = flags.group(3), flags.group(6)
    ndc_pair = re.search(
        r'(?m)^  %\d+ = fadd fast float (%\d+), -1\.000000e\+00\n'
        r'  %\d+ = fadd fast float (%\d+), -1\.000000e\+00$',
        ir,
    )
    if not ndc_pair:
        raise ValueError('no eye NDC pair in classifier')
    x2, y2 = ndc_pair.group(1), ndc_pair.group(2)
    anchor = line_of(ir, x2)
    if ' = phi float ' not in anchor:
        raise ValueError('classifier x2 (%s) is not the merge phi' % x2)
    m_store = re.search(
        r'(?m)^  (%\d+) = getelementptr \[64 x i32\], \[64 x i32\] addrspace\(3\)\* @"\\01\?gRayInfluences@@3PAIA", i32 0, i32 (%\d+)\n'
        r'  store i32 (%\d+), i32 addrspace\(3\)\* \1, align 4([^\n]*)\n'
        r'  call void @dx\.op\.barrier\(i32 80, i32 9\)',
        ir,
    )
    if not m_store:
        raise ValueError('no gRayInfluences store before barrier')
    gep_var, tid_var, val_var, tbaa = m_store.groups()
    start, end = ham.function_body(ir)
    body = ir[start:end]
    if body.count(anchor) != 1:
        raise ValueError('classifier anchor not unique')
    at_anchor = body.find(anchor)
    at_store = body.find(m_store.group(0))
    if at_store <= at_anchor:
        raise ValueError('gRayInfluences store precedes anchor')
    ndc_labels = list(LABEL.finditer(body[:at_anchor]))
    ndc_blk = '%' + ((ndc_labels[-1].group(1) or ndc_labels[-1].group(2)) if ndc_labels else '0')
    store_labels = list(LABEL.finditer(body[:at_store]))
    store_blk = '%' + ((store_labels[-1].group(1) or store_labels[-1].group(2)) if store_labels else '0')
    # Rewrite existing PHIs referencing ndc_blk -> %ham.cls.body and store_blk -> %ham.cls.join (after store)
    body = re.sub(
        r'(?m)^(  %\S+ = phi .*)$',
        lambda m: re.sub(re.escape(ndc_blk) + r' \]', '%ham.cls.body ]', m.group(1)),
        body,
    )
    at_store = body.find(m_store.group(0))
    after_store = re.sub(
        r'(?m)^(  %\S+ = phi .*)$',
        lambda m: re.sub(re.escape(store_blk) + r' \]', '%ham.cls.join ]', m.group(1)),
        body[at_store:],
    )
    body = body[:at_store] + after_store
    # Insert join block right before gRayInfluences store
    join_block = '\n'.join([
        '  br label %ham.cls.join',
        '',
        'ham.cls.join:',
        f'  %ham.cls.val = phi i32 [ {val_var}, {store_blk} ], [ 0, {ndc_blk} ]',
        f'  {gep_var} = getelementptr [64 x i32], [64 x i32] addrspace(3)* @"\\01?gRayInfluences@@3PAIA", i32 0, i32 {tid_var}',
        f'  store i32 %ham.cls.val, i32 addrspace(3)* {gep_var}, align 4{tbaa}',
        '  call void @dx.op.barrier(i32 80, i32 9)',
    ])
    body = body.replace(m_store.group(0), join_block, 1)
    # Insert conservative HAM2 check right after x2 phi (before G-buffer loads & 16-step march)
    prelude = [
        f'  %ham.nx = fadd fast float {x2}, -1.000000e+00',
        f'  %ham.ny = fadd fast float {y2}, -1.000000e+00',
    ] + visible('%ham.', '%ham.nx', '%ham.ny', right_var, on_var, margin=1.04) + [
        '  br i1 %ham.vis, label %ham.cls.body, label %ham.cls.join',
        '',
        'ham.cls.body:',
    ]
    body = body.replace(anchor, anchor + '\n'.join(prelude) + '\n', 1)
    return ir[:start] + body + ir[end:]


def gi_tetra(ir):
    """stereo_eye GI tetrahedral probe gather (9f2bc696899b39a7 checkerboard half-width and 812d405a279b6e85 full-res).
    Skips all depth/normal/3D-grid loads, tetra walk, and LitProbe reads outside each eye's lens ellipse.
    Uses a conservative 1.015 margin on the checkerboard variant so the bilateral resolve (9fab1879) never reads a
    HAM-zeroed neighbour inside the visible lens area."""
    if '%struct.LitProbe' not in ir or '%struct.Tetra' not in ir:
        raise ValueError('not GI tetra probe shader')
    b0 = cbv(ir, 0)
    t0 = re.findall(r'(?m)^  (%\d+) = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 0, i32 \d+, i32 0, i1 false\)', ir)
    if len(t0) != 1:
        raise ValueError('t0 handle: %d' % len(t0))
    m_t0 = re.search(
        r'(?m)^  %\d+ = call %dx\.types\.ResRet\.f32 @dx\.op\.textureLoad\.f32\(i32 66, %dx\.types\.Handle '
        + re.escape(t0[0]) + r', i32 0, i32 (%\d+), i32 (%\d+), i32 undef', ir)
    if not m_t0:
        raise ValueError('entry t0 depth load not found')
    px, py = m_t0.group(1), m_t0.group(2)
    before = ir[:m_t0.start()]
    prev_line_start = before.rfind('\n', 0, len(before) - 1) + 1
    anchor = before[prev_line_start:]
    is_checkerboard = (' = or i32 ' in anchor)
    margin = 1.015 if is_checkerboard else 1.0
    prelude = [
        f'  %ham.m = call {I} @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {b0}, i32 32)',
        f'  %ham.mx = extractvalue {I} %ham.m, 0',
        '  %ham.on = icmp ne i32 %ham.mx, 0',
        f'  %ham.l2 = call {F} @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {b0}, i32 2)',
        f'  %ham.W = extractvalue {F} %ham.l2, 0',
        f'  %ham.ih = extractvalue {F} %ham.l2, 3',
        '  %ham.half = fmul fast float %ham.W, 5.000000e-01',
        f'  %ham.xf = uitofp i32 {px} to float',
        f'  %ham.yf = uitofp i32 {py} to float',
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
    skip = []
    if '@dx.op.discard(' in ir:
        skip.append('  call void @dx.op.discard(i32 82, i1 true)')
    skip += [
        '  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 0, float 0.000000e+00)',
        '  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 1, float 0.000000e+00)',
        '  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 2, float 0.000000e+00)',
    ]
    # Custom skip_after with margin support
    start, end = ham.function_body(ir)
    body = ir[start:end]
    if body.count(anchor) != 1:
        raise ValueError('GI anchor not unique: ' + anchor.strip()[:100])
    at = body.find(anchor)
    labels = list(LABEL.finditer(body[:at]))
    block = '%' + ((labels[-1].group(1) or labels[-1].group(2)) if labels else '0')
    body = body.replace('\n  ret void', '\n  br label %ham.exit')
    body = re.sub(r'(?m)^(  %\S+ = phi .*)$',
                  lambda m: re.sub(re.escape(block) + r' \]', '%ham.body ]', m.group(1)), body)
    body = body.replace(anchor, anchor + '\n'.join(
        list(prelude) + visible('%ham.', '%ham.nx', '%ham.ny', '%ham.right', '%ham.on', margin=margin) +
        ['  br i1 %ham.vis, label %ham.body, label %ham.skip', '', 'ham.skip:'] + list(skip) +
        ['  br label %ham.exit', '', 'ham.body:']) + '\n', 1)
    return ir[:start] + body + '\n\nham.exit:\n  ret void' + ir[end:]


def bloom_tonemap_ham(ir):
    """stereo_bloom (ApplyBloomAndTonemapping 0x3583490) HAM2 recipe:
    - Bloom Downsample Mip 1 (83848f96): margin=1.04 (~50 px halo outside RenderLightsIntegrate's 1.0 ellipse),
      writes (0, 0, 0, 1) early without 9-tap SampleLevel + 9x HDR 1/(1+Y) normalization.
    - Bloom Downsample Mips 2..8 (5ab71b24): skipped (kept full-frame for halo diffusion).
    - Bloom Upsample (f985a6fa): skipped (CROP-bound 4-tap additive blend; adding discard regressed +7 us).
    - Tonemapping PS (7ed610db + 11 siblings): skipped (already at GDDR7 bandwidth floor ~181 us; t0 corners
      are DCC-zeroed by RenderLightsIntegrate, and HAM2 branch + CROP store regressed +20 us)."""
    if '%bd.ham_anchor =' in ir and '@dx.op.dot3.f32' in ir:
        anchor = line_of(ir, '%bd.ham_anchor')
        prelude = [
            '  %ham.on = and i1 %bd.st_on, true',
            '  %ham.right = fcmp fast oge float %bd.u, 5.000000e-01',
            '  %ham.u2 = fmul fast float %bd.u, 2.000000e+00',
            '  %ham.ur = fadd fast float %ham.u2, -1.000000e+00',
            '  %ham.eu = select i1 %ham.right, float %ham.ur, float %ham.u2',
            '  %ham.x2 = fmul fast float %ham.eu, 2.000000e+00',
            '  %ham.y2 = fmul fast float %bd.v, 2.000000e+00',
            '  %ham.nx = fadd fast float %ham.x2, -1.000000e+00',
            '  %ham.ny = fadd fast float %ham.y2, -1.000000e+00',
        ]
        skip = [
            '  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 0, float 0.000000e+00)',
            '  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 1, float 0.000000e+00)',
            '  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 2, float 0.000000e+00)',
            '  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 3, float 1.000000e+00)',
        ]
        return skip_after(ir, anchor, prelude, skip, margin=1.04)

    raise ValueError('only BloomDown Mip 1 (83848f96) benefits from HAM2')


# twin set the recipe is built on -> recipe; None: every file in the set
SETS = {
    'asym_ao': ao_aux,
    'asym_ao_es': cone_ao,
    'asym_ao_es_fov': cone_ao,
    'asym_ssr': ssr_classifier,
    'asym_ssr_es': ssr_trace,
    'asym_ssr_es_fov': ssr_trace,
    'stereo_bloom': bloom_tonemap_ham,
    'stereo_light_merge': tiled_light,
    'stereo_light_merge_fov': tiled_light,
    'stereo_merge': ambient,
    'stereo_ambient_eye': ambient,
    'stereo_eye': gi_tetra,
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
    parser.add_argument('--only', action='append', help='optional subset of SETS folder names to rebuild')
    args = parser.parse_args()
    skip_dir = args.skip if args.skip is not None else (args.base / 'stereo_light_merge')
    light = {p.name for p in skip_dir.glob('*.dxil')} if skip_dir.is_dir() else set()
    ok = failed = skipped = 0
    for folder, recipe in SETS.items():
        if args.only and folder not in args.only:
            continue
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
