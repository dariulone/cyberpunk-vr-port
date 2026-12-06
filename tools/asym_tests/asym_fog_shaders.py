"""Volumetric-fog shaders patched for the asymmetric projection (docs: memory cpvr-asym-projection).

The engine's volumetric fog (render-graph node 0x61C3BC) builds the ray of every froxel as

    ray = right * (tanX * ndc.x) + up * (tanY * ndc.y) + forward

with tanX/tanY from the prepare-scene block (b12 row 63, row 64 an additive term that is 0). There is no
off-centre term: P20/P21 -- where the view producer puts the projection's NDC shift next to the TAA
jitter -- never reach the ray. Under Stereo/AsymProjection.cpp's shift the froxels are lit for rays
~14 degrees away from the pixels they are drawn on, while the history is reprojected with the true
(shifted) matrix: light shafts hang in the wrong place, smear and break into blocks.

Each recipe subtracts the shift from the froxel's NDC wherever it is scaled into a ray:

    ndc' = ndc - (P2x - jitter)       P20/P21 = camera b1 row 8.z / 9.z, NDC jitter = b1 row 51.xy

all from the camera block the shader already binds, so the three numbers belong to one view and one
frame. With no shift (P2x == jitter) the result equals the original shader's. The jitter is excluded
because the native froxels are unjittered (the engine ignores P2x altogether).

2.5's engine stereo (Stereo/EngineStereo.cpp) runs the froxels of both eyes in one dispatch, the ray
from each eye's own inverse projection and position (b6 rows 24/29-31 left, 37/42-44 right) -- a path
the recipe above does not touch. But the scattering pass culls the fog's lights per 4x4x4 group with
tile planes from the CENTRE's projection and position (b6 rows 0-3 and 7), each eye's tiles folded onto
it. The engine's eyes differ from the centre by a convergence term; under the port's per-eye windows
(P20 +-0.2425, the centre the union of both) the planes miss each eye's tiles and the two eyes' fog lit
different lights (2026-10-23: green shafts and haze on a wall in one eye only, gone with the union
window). The second recipe gives the group's thread 0 its eye's numbers in the stereo branch only:

    P00 = 1 / inv.x     P20 = -inv.w / inv.x     position = the eye's    (inv = the eye's row 29 / 42)

the eye's vertical terms equal the centre's. The mono branch keeps the original values.

Output: <FNV-1a of the original>.dxil, a signed container with nothing appended; the plugin loads
them from `asym\\` beside itself and binds the twin while CyberpunkVR_AsymFogPatch is on.

  py -3.13 -B asym_fog_shaders.py --shaders DIR_WITH_ORIGINAL_DXIL --out OUT_DIR
"""
import argparse
import re
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'hidden_area_tests'))
import ham_shaders as ham          # disassemble / assemble / fnv1a / dxc + validator paths
import dxil_container as dc

# FNV-1a of the original -> name. All of them build froxel rays as above. The same three run at every
# VolumetricFogResolution (Low to Ultra); with ray tracing on the scattering pass is 168d... instead.
SHADERS = {
    0x1dc449918634d656: 'VolumetricFog scattering (froxel inject + history)',
    0x2ba4e029e1931fa9: 'VolumetricFog indirect pass',
    0x9535892c88d0f345: 'VolumetricFog integration',
    0x168d9acf8a2d71f2: 'VolumetricFog scattering, ray tracing on',
}

HANDLE = re.compile(r'(?m)^  (%\d+) = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 2, i32 \d+, i32 (\d+), i1 false\)')
# x: P20 = camera row 8.z, jitter row 51.x; y: P21 = row 9.z, jitter 51.y
AXES = ((8, 0), (9, 1))
PRELUDE = (
    '  {q}cp = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {h}, i32 {row})\n'
    '  {q}p = extractvalue %dx.types.CBufRet.f32 {q}cp, 2\n'
    '  {q}cj = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {h}, i32 51)\n'
    '  {q}j = extractvalue %dx.types.CBufRet.f32 {q}cj, {comp}\n'
    '  {q}s = fsub fast float {q}p, {q}j\n'
    '  {q}n = fsub fast float {ndc}, {q}s\n'
    '  {out} = fmul fast float {scale}, {q}n')


def cbv_handle(ir, register):
    found = [h for h, r in HANDLE.findall(ir) if int(r) == register]
    if len(found) != 1:
        raise ValueError('expected one handle for b%d, found %d' % (register, len(found)))
    return found[0]


def shift_rays(ir):
    b12, b1 = cbv_handle(ir, 12), cbv_handle(ir, 1)
    loads = re.findall(r'(?m)^  (%\d+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, '
                       r'%dx\.types\.Handle ' + re.escape(b12) + r', i32 64\)', ir)
    if not loads:
        raise ValueError('no ray-scale load (b12 row 64)')
    sites = 0
    for k, load in enumerate(loads):
        for c, (row, comp) in enumerate(AXES):
            m = re.search(r'(?m)^  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 ' + re.escape(load) + ', %d$' % c, ir)
            if not m:
                raise ValueError('row 64 component %d of %s not extracted' % (c, load))
            value = m.group(1)
            adds = re.findall(r'(?m)^  (%\d+) = fadd fast float (?:' + re.escape(value) + r', %\d+|%\d+, ' + re.escape(value) + r')$', ir)
            if len(adds) != 1:
                raise ValueError('ray scale %s: %d adds' % (value, len(adds)))
            scale = adds[0]
            # every ray built with this scale: scale * ndc, either operand order
            muls = re.findall(r'(?m)^  (%\d+) = fmul fast float (?:' + re.escape(scale) + r', (%\d+)|(%\d+), ' + re.escape(scale) + r')$', ir)
            if not muls:
                raise ValueError('ray scale %s: no multiply' % scale)
            for j, (out, ndc_a, ndc_b) in enumerate(muls):
                prelude = PRELUDE.format(q='%%asym.%d.%d.%d.' % (k, c, j), h=b1, row=row, comp=comp,
                                         ndc=ndc_a or ndc_b, out=out, scale=scale)
                ir, n = re.subn(r'(?m)^  ' + re.escape(out) + r' = fmul fast float .*$', lambda _m: prelude, ir, count=1)
                if n != 1:
                    raise ValueError('ray multiply %s not rewritten' % out)
                sites += 1
    return ir, sites


# b6 rows of the stereo branch: (eye position, inverse projection row 0) per eye; the centre's P00 / P20
# (rows 0 / 2, .x) and position (row 7) feed the light tiles.
EYE_ROWS = ((24, 29), (37, 42))
CENTRE = (('p00', 0, 0), ('p20', 2, 0), ('x', 7, 0), ('y', 7, 1), ('z', 7, 2))


def cb_load(ir, handle, row):
    return re.findall(r'(?m)^  (%\d+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, '
                      r'%dx\.types\.Handle ' + re.escape(handle) + r', i32 %d\)' % row, ir)


def extracted(ir, load, comp):
    m = re.search(r'(?m)^  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 ' + re.escape(load) + ', %d$' % comp, ir)
    if not m:
        raise ValueError('component %d of %s not extracted' % (comp, load))
    return m.group(1)


def eye_tiles(ir):
    """The stereo branch's light tiles from the eye's own frustum (module docstring); 0 sites for a shader
    without them (the indirect pass, the integration, every 2.31 original)."""
    b6 = cbv_handle(ir, 6)
    centre_loads = {row: cb_load(ir, b6, row) for row in (0, 2, 7)}
    eye_loads = [(cb_load(ir, b6, pos), cb_load(ir, b6, inv)) for pos, inv in EYE_ROWS]
    if not centre_loads[0] or not eye_loads[0][0]:
        return ir, 0
    if any(len(v) != 1 for v in centre_loads.values()) or any(len(p) != 1 or len(i) != 1 for p, i in eye_loads):
        raise ValueError('eye tiles: b6 rows 0/2/7/24/29/37/42 not loaded once each')
    # the branch into the left eye's loads: br i1 <mono>, label %merge, label %left
    left = ir[:ir.index('  ' + eye_loads[0][0][0] + ' = ')].rsplit('; <label>:', 1)[1].split()[0]
    m = re.search(r'(?m)^  br i1 (%\d+), label %\d+, label %' + left + '$', ir)
    if not m:
        raise ValueError('eye tiles: no stereo branch into label %s' % left)
    mono = m.group(1)

    def phi(right, left_value):
        found = re.findall(r'(?m)^  (%\d+) = phi float \[ ' + re.escape(right) + r', %\d+ \], \[ ' + re.escape(left_value) +
                           r', %\d+ \], \[ undef, %0 \]$', ir)
        if len(found) != 1:
            raise ValueError('eye tiles: %d phis of %s / %s' % (len(found), right, left_value))
        return found[0]
    (lp, li), (rp, ri) = [(p[0], i[0]) for p, i in eye_loads]
    pos = [phi(extracted(ir, rp, c), extracted(ir, lp, c)) for c in range(3)]
    inv_x, inv_w = (phi(extracted(ir, ri, c), extracted(ir, li, c)) for c in (0, 3))
    eye = {
        'p00': ['  %eyetile.p00.e = fdiv fast float 1.000000e+00, ' + inv_x],
        'p20': ['  %eyetile.p20.q = fdiv fast float ' + inv_w + ', ' + inv_x,
                '  %eyetile.p20.e = fsub fast float -0.000000e+00, %eyetile.p20.q'],
    }
    sites = 0
    for name, row, comp in CENTRE:
        load = centre_loads[row][0]
        target = extracted(ir, load, comp)
        if ir.index('  ' + target + ' = ') < ir.index('  ' + pos[0] + ' = '):
            raise ValueError('eye tiles: centre %s read before the eye phis' % name)
        value = '%eyetile.' + name + '.e' if name in eye else pos['xyz'.index(name)]
        lines = ['  %%eyetile.%s.c = extractvalue %%dx.types.CBufRet.f32 %s, %d' % (name, load, comp)] + eye.get(name, []) + \
                ['  %s = select i1 %s, float %%eyetile.%s.c, float %s' % (target, mono, name, value)]
        ir, n = re.subn(r'(?m)^  ' + re.escape(target) + r' = extractvalue .*$', lambda _m: '\n'.join(lines), ir, count=1)
        if n != 1:
            raise ValueError('eye tiles: %s not rewritten' % target)
        sites += 1
    return ir, sites


def stereo_fog_right_plane(ir):
    """2.5 engine stereo FogVolume/light tile right frustum plane fix (Bug #1, 2026-12-05).

    In the stereo branch of the VolumetricFog scattering pass (601954c7c7c00b49, f60d19af775ca034),
    each 4x4x4 workgroup steps X by 2 tiles (`shl i32 %groupX, 1`, wrapped modulo `froxelWidth * 0.25`)
    so one group covers `[2*t, 2*t + 2]`. The left tile plane is `Hx*P20 + (Hx - 2*t)`, but the engine
    computes the right tile plane as `P23 - left = 1.0 - left` (width 1 tile, identical to the mono
    branch) instead of `2.0 - left` (width 2 tiles). That halves every stereo tile frustum horizontally
    and culls FogVolumes (including their lightChannelMask) and local lights on the right half of each
    tile. Replace `fsub fast float %p23, %left` with `fsub fast float (%p23 + %p23), %left` in the
    stereo `shl 1` block only; mono is untouched."""
    pat = re.compile(
        r'(?m)(^  %\d+ = shl i32 %\d+, 1\n'
        r'  %\d+ = uitofp i32 %\d+ to float\n'
        r'  %\d+ = fmul fast float %\d+, 2\.500000e-01\n'
        r'  %\d+ = frem fast float %\d+, %\d+\n'
        r'  %\d+ = fptoui float %\d+ to i32\n'
        r'  %\d+ = fptoui float %\d+ to i32\n'
        r'  %\d+ = uitofp i32 %\d+ to float\n'
        r'  %\d+ = uitofp i32 %\d+ to float\n'
        r'  %\d+ = fsub fast float %\d+, %\d+\n'
        r'  %\d+ = fsub fast float %\d+, %\d+\n'
        r'  (%\d+) = fadd fast float %\d+, %\d+\n'
        r'  %\d+ = fsub fast float %\d+, %\d+\n)'
        r'  (%\d+) = fsub fast float (%\d+), \2$'
    )
    matches = list(pat.finditer(ir))
    if not matches:
        return ir, 0
    if len(matches) != 1:
        raise ValueError('stereo_fog_right_plane: expected 1 match, found %d' % len(matches))
    m = matches[0]
    prefix, left_v, right_v, one_v = m.group(1), m.group(2), m.group(3), m.group(4)
    replacement = (
        prefix
        + f'  %sfp.two = fadd fast float {one_v}, {one_v}\n'
        + f'  {right_v} = fsub fast float %sfp.two, {left_v}'
    )
    return ir[:m.start()] + replacement + ir[m.end():], 1


# THE SCATTERING HISTORY, LONGER WHILE THE VIEW HOLDS STILL. Each froxel is sampled at
# cell + frac(COM row 10 - 0.5 + noise)  -- a new offset every frame -- and blended into its reprojected history at
# 0.98. Near a light's cone edge the samples land in and out of the cone, and the 2 % of a new sample left the haze
# under lit signs stepping on a still camera (2026-10-27, crossing at -2413.6, -958.2, 23:00, cloudy). Canopy band,
# mean per-pixel max step over 12 grabs: Medium 3.7, Ultra 1.0-1.1 (smaller froxels). The per-frame offset frozen
# removes the steps but resolves every point light into a round blob; half the offset changes nothing. A longer
# history keeps less of each new sample: 0.99 gave 1.7-2.2, 0.995 gave 1.0 = Ultra -- but a long history also
# smears the haze while the view moves and leaves a long trail behind moving lights. So the weight follows how far
# the reprojection moved this froxel: the history sample's texel against the froxel's own (row 43 .yzw = the
# volume's size), 0.995 at rest, down to the native 0.98 at a quarter texel and beyond (a 30 deg/s head turn is
# about a third of a texel per frame at 80 fps).
NATIVE_HISTORY = 'float 0x3FEF5C2900000000, float 0.000000e+00'   # select(valid, 0.98, 0)
REST_WEIGHT, MOVING_WEIGHT, FULL_MOTION_TEXELS = 0.995, 0.98, 0.25


def ir_float(value):
    import struct
    single = struct.unpack('<f', struct.pack('<f', value))[0]
    return '0x%016X' % struct.unpack('<Q', struct.pack('<d', single))[0]


def motion_history(ir):
    """0 sites for a shader without the scattering history (the indirect pass, the integration).

    In addition to motion-adaptive rest weight (0.995 on normal-range bright lights tapering to native 0.98 in
    the dim FP16 subnormal range < 2^-14), applies unbiased FP16 stochastic rounding to the blended RGB using
    the froxel's temporally animated 3D blue noise so dim night-sky inscatter (~1e-6) never stalls in the
    R16G16B16A16_FLOAT subnormal round-to-nearest dead zone (2^-25)."""
    sites = re.findall(r'(?m)^  (%\d+) = select i1 (%\d+), ' + re.escape(NATIVE_HISTORY) + '$', ir)
    if not sites:
        return ir, 0
    if len(sites) != 1:
        raise ValueError('history weight: %d sites' % len(sites))
    weight, valid = sites[0]
    alpha = re.search(r'(?m)^  ' + re.escape(valid) + r' = fcmp fast ogt float (%\d+), 0\.000000e\+00$', ir).group(1)
    sample = re.search(r'(?m)^  ' + re.escape(alpha) + r' = extractvalue %dx\.types\.ResRet\.f32 (%\d+), 3$', ir).group(1)
    coords = re.search(r'(?m)^  ' + re.escape(sample) + r' = call %dx\.types\.ResRet\.f32 @dx\.op\.sampleLevel\.f32\(i32 62, '
                       r'%dx\.types\.Handle %\d+, %dx\.types\.Handle %\d+, float (%\d+), float (%\d+), float (%\d+), ', ir)
    if not coords:
        raise ValueError('history sample coordinates not found')
    # Locate the 3 RGB history channels, new channels, and blended output adds right after `weight`.
    hist_rgb = [re.search(r'(?m)^  (%\d+) = extractvalue %dx\.types\.ResRet\.f32 ' + re.escape(sample) + f', {c}$', ir).group(1)
                for c in range(3)]
    blends = []
    for c, hval in enumerate(hist_rgb):
        sub_m = re.search(r'(?m)^  (%\d+) = fsub fast float ' + re.escape(hval) + r', (%\d+)$', ir)
        if not sub_m:
            raise ValueError('history fsub for channel %d not found' % c)
        diff, new_val = sub_m.group(1), sub_m.group(2)
        mul_m = re.search(r'(?m)^  (%\d+) = fmul fast float (?:' + re.escape(weight) + r', ' + re.escape(diff) +
                          r'|' + re.escape(diff) + r', ' + re.escape(weight) + r')$', ir)
        if not mul_m:
            raise ValueError('history fmul for channel %d not found' % c)
        prod = mul_m.group(1)
        add_m = re.search(r'(?m)^  (%\d+) = fadd fast float (?:' + re.escape(prod) + r', ' + re.escape(new_val) +
                          r'|' + re.escape(new_val) + r', ' + re.escape(prod) + r')$', ir)
        if not add_m:
            raise ValueError('history fadd for channel %d not found' % c)
        blends.append((c, hval, new_val, prod, add_m.group(1)))
    # Locate the 3 temporally animated [0, 1) blue-noise Frc values already computed per froxel.
    bn_m = re.search(
        r'(?m)^  (%\d+) = call %dx\.types\.ResRet\.f32 @dx\.op\.textureLoad\.f32\(i32 66, %dx\.types\.Handle %\d+, '
        r'i32 0, i32 %\d+, i32 %\d+, i32 %\d+, i32 undef, i32 undef, i32 undef\)', ir)
    if not bn_m:
        raise ValueError('3D blue noise textureLoad not found')
    bn_pos = bn_m.end()
    frcs = re.findall(r'(?m)^  (%\d+) = call float @dx\.op\.unary\.f32\(i32 22, float %\d+\)', ir[bn_pos:bn_pos + 1600])
    if len(frcs) < 3:
        raise ValueError('expected 3 blue noise Frc values, found %d' % len(frcs))
    noise_rgb = frcs[:3]

    threads = [re.search(r'(?m)^  (%\d+) = call i32 @dx\.op\.threadId\.i32\(i32 93, i32 ' + str(c) + r'\)', ir).group(1)
               for c in range(3)]
    size = cbv_handle(ir, 12)   # the prepare-scene block: row 43 .yzw = the froxel volume's size
    if not cb_load(ir, size, 43):
        raise ValueError('volume size (b12 row 43) not loaded')
    lines = ['  %%mh.size = call %%dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %%dx.types.Handle %s, i32 43)' % size]
    for axis in range(3):
        a = 'xyz'[axis]
        lines += [
            '  %%mh.n%s = extractvalue %%dx.types.CBufRet.f32 %%mh.size, %d' % (a, axis + 1),
            '  %%mh.t%s = uitofp i32 %s to float' % (a, threads[axis]),
            '  %%mh.c%s = fadd fast float %%mh.t%s, 5.000000e-01' % (a, a),
            '  %%mh.h%s = fmul fast float %s, %%mh.n%s' % (a, coords.group(axis + 1), a),
            '  %%mh.d%s = fsub fast float %%mh.h%s, %%mh.c%s' % (a, a, a),
            '  %%mh.a%s = call float @dx.op.unary.f32(i32 6, float %%mh.d%s)' % (a, a),
        ]
    # Taper the rest-weight bonus (0.98 -> 0.995) to bright local lights (>= 2e-4) so dim night sky and horizon
    # fog converge at native 0.98 speed, and reject zero-RGB history cells (e.g. fade-in from black with A > 0)
    # when new radiance is non-zero so the whole sky initializes immediately instead of lagging behind disocclusions.
    new_rgb = [b[2] for b in blends]
    lines += [
        '  %mh.xy = call float @dx.op.binary.f32(i32 35, float %mh.ax, float %mh.ay)',
        '  %mh.m = call float @dx.op.binary.f32(i32 35, float %mh.xy, float %mh.az)',
        '  %%mh.s = fmul fast float %%mh.m, %s' % ir_float(1.0 / FULL_MOTION_TEXELS),
        '  %mh.k = call float @dx.op.binary.f32(i32 36, float %mh.s, float 1.000000e+00)',
        '  %mh.still = fsub fast float 1.000000e+00, %mh.k',
        f'  %mh.nr0 = call float @dx.op.binary.f32(i32 35, float {new_rgb[0]}, float {new_rgb[1]})',
        f'  %mh.nr = call float @dx.op.binary.f32(i32 35, float %mh.nr0, float {new_rgb[2]})',
        f'  %mh.hr0 = call float @dx.op.binary.f32(i32 35, float {hist_rgb[0]}, float {hist_rgb[1]})',
        f'  %mh.hr = call float @dx.op.binary.f32(i32 35, float %mh.hr0, float {hist_rgb[2]})',
        '  %mh.pk = call float @dx.op.binary.f32(i32 35, float %mh.nr, float %mh.hr)',
        '  %mh.pks = fmul fast float %mh.pk, 1.000000e+03',
        '  %mh.br = call float @dx.op.binary.f32(i32 36, float %mh.pks, float 1.000000e+00)',
        '  %mh.rb0 = fmul fast float %mh.still, %mh.br',
        '  %%mh.rb = fmul fast float %%mh.rb0, %s' % ir_float(REST_WEIGHT - MOVING_WEIGHT),
        '  %%mh.w = fadd fast float %s, %%mh.rb' % ir_float(MOVING_WEIGHT),
        '  %mh.hpos = fcmp fast ogt float %mh.hr, 0.000000e+00',
        '  %mh.nzero = fcmp fast ole float %mh.nr, 0.000000e+00',
        '  %mh.rgbok = or i1 %mh.hpos, %mh.nzero',
        f'  %mh.vok = and i1 {valid}, %mh.rgbok',
        f'  {weight} = select i1 %mh.vok, float %mh.w, float 0.000000e+00',
    ]
    ir, n = re.subn(r'(?m)^  ' + re.escape(weight) + r' = select i1 .*$', lambda _m: '\n'.join(lines), ir, count=1)
    if n != 1:
        raise ValueError('history weight not rewritten')

    # Unbiased FP16 stochastic rounding on each blended RGB channel: y_out = max(0, y + (u - 0.5) * ulp_fp16(y)).
    subnorm_ulp = ir_float(2.0 ** -24)
    for c, _hval, new_val, prod, out_val in blends:
        tag = 'rgb'[c]
        u = noise_rgb[c]
        sr = '\n'.join([
            f'  %sr.{tag}.y = fadd fast float {prod}, {new_val}',
            f'  %sr.{tag}.bi = bitcast float %sr.{tag}.y to i32',
            f'  %sr.{tag}.eb = and i32 %sr.{tag}.bi, 2139095040',
            f'  %sr.{tag}.ub = sub i32 %sr.{tag}.eb, 83886080',
            f'  %sr.{tag}.un = bitcast i32 %sr.{tag}.ub to float',
            f'  %sr.{tag}.hi = icmp ugt i32 %sr.{tag}.eb, 947912704',
            f'  %sr.{tag}.ulp = select i1 %sr.{tag}.hi, float %sr.{tag}.un, float {subnorm_ulp}',
            f'  %sr.{tag}.off = fadd fast float {u}, -5.000000e-01',
            f'  %sr.{tag}.d = fmul fast float %sr.{tag}.off, %sr.{tag}.ulp',
            f'  %sr.{tag}.s = fadd fast float %sr.{tag}.y, %sr.{tag}.d',
            f'  {out_val} = call float @dx.op.binary.f32(i32 35, float %sr.{tag}.s, float 0.000000e+00)',
        ])
        ir, rn = re.subn(r'(?m)^  ' + re.escape(out_val) + r' = fadd fast float .*$', lambda _m, r=sr: r, ir, count=1)
        if rn != 1:
            raise ValueError('stochastic rounding for channel %d (%s) not rewritten' % (c, out_val))
    return ir, 1


def stereo_history_sync(ir):
    """Cross-eye world-space temporal history sync for 2.5 engine stereo (Bug #5, 2026-12-05).

    VolumetricFog scattering (601954c7c7c00b49, f60d19af775ca034) reprojects each froxel into the
    previous frame's 3D history (`t1`) with ~0.98 temporal weight. Under VR stereo with asymmetric
    per-eye frustums (P20 +-0.2425) and 64 mm IPD parallax around foreground occluders (e.g. open
    vehicle doors), a fast-moving local light near one eye's frustum edge or behind a door edge
    seeds `t1` in one eye only and then smears for tens of meters down the road in only that eye
    while the other eye remains dark (missing red taillight beams during the Riders on the Storm
    chase).

    In the stereo branch only (mono is untouched), also reproject the froxel's world position into
    the OTHER eye's previous-frame matrix (already loaded from b6 rows 33..36 and 46..49), sample
    the other eye's half of `t1` (clamped strictly to its half), and combine valid (`alpha > 0`)
    samples: average `0.5 * (own + other)` when both are valid, or fall back directly to `other`
    when `own` was off-screen or occluded. Volumetric scattering is world-space coherent, so both
    eyes immediately lock to identical trails and intensity."""
    if 'gDoBlur@@3IA' not in ir:
        return ir, 0
    b6 = cbv_handle(ir, 6)
    b12 = cbv_handle(ir, 12)
    # Match the stereo prev_viewProj block (only present in 2.5 stereo scattering shaders).
    pat_vp = re.compile(
        r'(?m)^; <label>:(\d+)\s+; preds = (%\d+)\n'
        r'  (%\d+) = fcmp fast ogt float %\d+, 0\.000000e\+00\n'
        r'(?:  %\d+ = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle '
        + re.escape(b6) + r', i32 (?:46|47|48|49|33|34|35|36)\).*?\n'
        r'(?:  %\d+ = extractvalue %dx\.types\.CBufRet\.f32 %\d+, [0-3]\n){4}){8}'
        r'((?:  %\d+ = select i1 \3, float %\d+, float %\d+\n){16})'
        r'  br label %(\d+)$'
    )
    m_vp = pat_vp.search(ir)
    if not m_vp:
        return ir, 0
    lbl_st, _pred_st, is_right, selects_txt, lbl_merge1 = (
        m_vp.group(1), m_vp.group(2), m_vp.group(3), m_vp.group(4), m_vp.group(5)
    )
    # Extract the 16 select (right_val, left_val) pairs in order:
    # 0..3: col0 of row0..3 (m00, m10, m20, m30)
    # 4..7: col1 of row0..3 (m01, m11, m21, m31)
    # 8..11: col2 of row0..3 (m02, m12, m22, m32)
    # 12..15: col3 of row0..3 (m03, m13, m23, m33)
    sel_pairs = re.findall(r'select i1 ' + re.escape(is_right) + r', float (%\d+), float (%\d+)', selects_txt)
    if len(sel_pairs) != 16:
        raise ValueError('stereo_history_sync: expected 16 selects, got %d' % len(sel_pairs))

    # Locate the mono merge predecessor & world pos (%wx, %wy, %wz) at lbl_merge1.
    m_m1 = re.search(
        r'(?m)^; <label>:' + lbl_merge1 + r'\s+; preds = %(\d+), %' + lbl_st + r'\n'
        r'((?:  %\d+ = phi float \[ %\d+, %' + lbl_st + r' \], \[ %\d+, %\d+ \]\n){16})'
        r'  %\d+ = fmul fast float %\d+, (%\d+)\n'
        r'  %\d+ = call float @dx\.op\.tertiary\.f32\(i32 46, float (%\d+), float %\d+, float %\d+\).*\n'
        r'  %\d+ = call float @dx\.op\.tertiary\.f32\(i32 46, float (%\d+), float %\d+, float %\d+\)',
        ir,
    )
    if not m_m1:
        raise ValueError('stereo_history_sync: merge1 block %s not matched' % lbl_merge1)
    lbl_mono, wx, wy, wz = m_m1.group(1), m_m1.group(3), m_m1.group(4), m_m1.group(5)

    # Locate the second merge block (u, v, w, valid) right after stereo uv mapping.
    m_m2 = re.search(
        r'(?m)^; <label>:(\d+)\s+; preds = %(\d+), %(\d+), %' + lbl_merge1 + r', %(\d+)\n'
        r'  (%\d+) = phi float \[ %\d+, %\2 \], \[ %\d+, %\3 \], \[ %\d+, %' + lbl_merge1 + r' \], \[ 0\.000000e\+00, %\4 \]\n'
        r'  (%\d+) = phi float \[ %\d+, %\2 \], \[ %\d+, %\3 \], \[ %\d+, %' + lbl_merge1 + r' \], \[ 0\.000000e\+00, %\4 \]\n'
        r'  (%\d+) = phi float \[ %\d+, %\2 \], \[ %\d+, %\3 \], \[ %\d+, %' + lbl_merge1 + r' \], \[ 0\.000000e\+00, %\4 \]\n'
        r'  (%\d+) = phi float \[ %\d+, %\2 \], \[ %\d+, %\3 \], \[ %\d+, %' + lbl_merge1 + r' \], \[ 0\.000000e\+00, %\4 \]$',
        ir,
    )
    if not m_m2:
        raise ValueError('stereo_history_sync: merge2 block after %s not matched' % lbl_merge1)
    lbl_m2, lbl_r_uv, lbl_l_uv, lbl_nohist = m_m2.group(1), m_m2.group(2), m_m2.group(3), m_m2.group(4)
    own_valid = m_m2.group(8)

    # Locate gDoBlur + history entry branch on own_valid.
    m_gate = re.search(
        r'(?m)^  (%\d+) = fcmp fast ole float ' + re.escape(own_valid) + r', 0\.000000e\+00\n'
        r'(  %\d+ = zext i1 \1 to i32\n'
        r'  %\d+ = atomicrmw or i32 addrspace\(3\)\* @"\\01\?gDoBlur@@3IA", i32 %\d+ seq_cst\n)'
        r'  (%\d+) = fcmp fast ogt float ' + re.escape(own_valid) + r', 0\.000000e\+00$',
        ir,
    )
    if not m_gate:
        raise ValueError('stereo_history_sync: history gate on %s not matched' % own_valid)

    # Locate the history sampleLevel and its 4 extracted channels.
    m_samp = re.search(
        r'(?m)^  (%\d+) = call %dx\.types\.ResRet\.f32 @dx\.op\.sampleLevel\.f32\(i32 62, '
        r'%dx\.types\.Handle (%\d+), %dx\.types\.Handle (%\d+), float %\d+, float %\d+, float %\d+, '
        r'float undef, i32 0, i32 0, i32 0, float 0\.000000e\+00\).*\n'
        r'  (%\d+) = extractvalue %dx\.types\.ResRet\.f32 \1, 0\n'
        r'  (%\d+) = extractvalue %dx\.types\.ResRet\.f32 \1, 1\n'
        r'  (%\d+) = extractvalue %dx\.types\.ResRet\.f32 \1, 2\n'
        r'  (%\d+) = extractvalue %dx\.types\.ResRet\.f32 \1, 3$',
        ir,
    )
    if not m_samp:
        raise ValueError('stereo_history_sync: history sampleLevel not matched')
    t1_handle, samp_handle = m_samp.group(2), m_samp.group(3)
    own_rgba = [m_samp.group(4), m_samp.group(5), m_samp.group(6), m_samp.group(7)]

    # 1) Build OTHER-eye reprojection inside lbl_st right before `br label %lbl_merge1`.
    other_lines = []
    # Flip select operands: when current eye is Right (is_right=true), other eye is Left (lval), else Right (rval).
    for idx, (rval, lval) in enumerate(sel_pairs):
        other_lines.append(f'  %shs.m{idx} = select i1 {is_right}, float {lval}, float {rval}')
    # Row r in 0..3 uses col0=r, col1=4+r, col2=8+r, col3=12+r.
    for r, comp in enumerate(('cx', 'cy', 'cz', 'cw')):
        other_lines += [
            f'  %shs.{comp}0 = fmul fast float %shs.m{r}, {wx}',
            f'  %shs.{comp}1 = call float @dx.op.tertiary.f32(i32 46, float {wy}, float %shs.m{4 + r}, float %shs.{comp}0)',
            f'  %shs.{comp}2 = call float @dx.op.tertiary.f32(i32 46, float {wz}, float %shs.m{8 + r}, float %shs.{comp}1)',
            f'  %shs.{comp} = fadd fast float %shs.{comp}2, %shs.m{12 + r}',
        ]
    other_lines += [
        '  %shs.wpos = fcmp fast ogt float %shs.cw, 0x3F1A36E2E0000000',
        '  %shs.aw = call float @dx.op.unary.f32(i32 6, float %shs.cw)',
        '  %shs.aw_safe = call float @dx.op.binary.f32(i32 35, float %shs.aw, float 0x3E7AD7F2A0000000)',
        '  %shs.nx = fdiv fast float %shs.cx, %shs.aw_safe',
        '  %shs.ny = fdiv fast float %shs.cy, %shs.aw_safe',
        '  %shs.nz = fdiv fast float %shs.cz, %shs.aw_safe',
        '  %shs.hx = fmul fast float %shs.nx, 5.000000e-01',
        '  %shs.hy = fmul fast float %shs.ny, -5.000000e-01',
        '  %shs.v0 = fadd fast float %shs.hy, 5.000000e-01',
        f'  %shs.c26 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {b12}, i32 26)',
        '  %shs.c26x = extractvalue %dx.types.CBufRet.f32 %shs.c26, 0',
        '  %shs.c26y = extractvalue %dx.types.CBufRet.f32 %shs.c26, 1',
        '  %shs.z0 = fmul fast float %shs.c26x, %shs.nz',
        '  %shs.z1 = fadd fast float %shs.z0, %shs.c26y',
        f'  %shs.c25 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {b12}, i32 25)',
        '  %shs.c25x = extractvalue %dx.types.CBufRet.f32 %shs.c25, 0',
        '  %shs.c25y = extractvalue %dx.types.CBufRet.f32 %shs.c25, 1',
        '  %shs.z2 = fmul fast float %shs.z1, %shs.c25x',
        '  %shs.z3 = fadd fast float %shs.z2, %shs.c25y',
        '  %shs.z4 = call float @dx.op.binary.f32(i32 35, float %shs.z3, float 0x3E7AD7F2A0000000)',
        '  %shs.linz = fdiv fast float 1.000000e+00, %shs.z4',
        f'  %shs.c44 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {b12}, i32 44)',
        '  %shs.c44y = extractvalue %dx.types.CBufRet.f32 %shs.c44, 1',
        '  %shs.c44w = extractvalue %dx.types.CBufRet.f32 %shs.c44, 3',
        '  %shs.s0 = fmul fast float %shs.c44w, %shs.linz',
        '  %shs.s1 = call float @dx.op.unary.f32(i32 6, float %shs.s0)',
        '  %shs.s2 = call float @dx.op.unary.f32(i32 23, float %shs.s1)',
        '  %shs.s3 = fmul fast float %shs.s2, %shs.c44y',
        '  %shs.w0 = call float @dx.op.unary.f32(i32 21, float %shs.s3)',
        '  %shs.sw = fadd fast float %shs.w0, -5.000000e-01',
        '  %shs.ax = call float @dx.op.unary.f32(i32 6, float %shs.hx)',
        '  %shs.ay = call float @dx.op.unary.f32(i32 6, float %shs.hy)',
        '  %shs.az = call float @dx.op.unary.f32(i32 6, float %shs.sw)',
        '  %shs.ox = fcmp fast ogt float %shs.ax, 5.000000e-01',
        '  %shs.oy = fcmp fast ogt float %shs.ay, 5.000000e-01',
        '  %shs.oz = fcmp fast ogt float %shs.az, 5.000000e-01',
        '  %shs.o0 = or i1 %shs.ox, %shs.oy',
        '  %shs.o1 = or i1 %shs.o0, %shs.oz',
        '  %shs.notw = xor i1 %shs.wpos, true',
        '  %shs.out = or i1 %shs.o1, %shs.notw',
        '  %shs.ok0 = select i1 %shs.out, float 0.000000e+00, float 1.000000e+00',
        '  %shs.uq = fmul fast float %shs.nx, 2.500000e-01',
        f'  %shs.ubias = select i1 {is_right}, float 2.500000e-01, float 7.500000e-01',
        '  %shs.u0 = fadd fast float %shs.uq, %shs.ubias',
        f'  %shs.o_is_left0 = select i1 {is_right}, float 1.000000e+00, float 0.000000e+00',
    ]

    # 2) Carry through merge1 and merge2 with phi nodes.
    phi1 = '\n'.join([
        f'  %shs.u1 = phi float [ %shs.u0, %{lbl_st} ], [ 0.000000e+00, %{lbl_mono} ]',
        f'  %shs.v1 = phi float [ %shs.v0, %{lbl_st} ], [ 0.000000e+00, %{lbl_mono} ]',
        f'  %shs.w1 = phi float [ %shs.w0, %{lbl_st} ], [ 0.000000e+00, %{lbl_mono} ]',
        f'  %shs.ok1 = phi float [ %shs.ok0, %{lbl_st} ], [ 0.000000e+00, %{lbl_mono} ]',
        f'  %shs.ol1 = phi float [ %shs.o_is_left0, %{lbl_st} ], [ 0.000000e+00, %{lbl_mono} ]',
    ])
    phi2 = '\n'.join([
        f'  %shs.u = phi float [ %shs.u1, %{lbl_r_uv} ], [ %shs.u1, %{lbl_l_uv} ], [ %shs.u1, %{lbl_merge1} ], [ 0.000000e+00, %{lbl_nohist} ]',
        f'  %shs.v = phi float [ %shs.v1, %{lbl_r_uv} ], [ %shs.v1, %{lbl_l_uv} ], [ %shs.v1, %{lbl_merge1} ], [ 0.000000e+00, %{lbl_nohist} ]',
        f'  %shs.w = phi float [ %shs.w1, %{lbl_r_uv} ], [ %shs.w1, %{lbl_l_uv} ], [ %shs.w1, %{lbl_merge1} ], [ 0.000000e+00, %{lbl_nohist} ]',
        f'  %shs.ok = phi float [ %shs.ok1, %{lbl_r_uv} ], [ %shs.ok1, %{lbl_l_uv} ], [ %shs.ok1, %{lbl_merge1} ], [ 0.000000e+00, %{lbl_nohist} ]',
        f'  %shs.ol = phi float [ %shs.ol1, %{lbl_r_uv} ], [ %shs.ol1, %{lbl_l_uv} ], [ %shs.ol1, %{lbl_merge1} ], [ 0.000000e+00, %{lbl_nohist} ]',
    ])

    # 3) Sample other eye's half of t1 right after own sample extraction, and combine.
    r_own, g_own, b_own, a_own = own_rgba
    combine_lines = [
        f'  %shs.s43 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {b12}, i32 43)',
        '  %shs.fw = extractvalue %dx.types.CBufRet.f32 %shs.s43, 1',
        '  %shs.invw = fdiv fast float 1.000000e+00, %shs.fw',
        '  %shs.lo_max = fsub fast float 5.000000e-01, %shs.invw',
        '  %shs.hi_min = fadd fast float 5.000000e-01, %shs.invw',
        '  %shs.o_left = fcmp fast ogt float %shs.ol, 5.000000e-01',
        '  %shs.min_u = select i1 %shs.o_left, float 0.000000e+00, float %shs.hi_min',
        '  %shs.max_u = select i1 %shs.o_left, float %shs.lo_max, float 1.000000e+00',
        '  %shs.uc0 = call float @dx.op.binary.f32(i32 35, float %shs.u, float %shs.min_u)',
        '  %shs.uc = call float @dx.op.binary.f32(i32 36, float %shs.uc0, float %shs.max_u)',
        f'  %shs.os = call %dx.types.ResRet.f32 @dx.op.sampleLevel.f32(i32 62, %dx.types.Handle {t1_handle}, %dx.types.Handle {samp_handle}, float %shs.uc, float %shs.v, float %shs.w, float undef, i32 0, i32 0, i32 0, float 0.000000e+00)',
        '  %shs.or = extractvalue %dx.types.ResRet.f32 %shs.os, 0',
        '  %shs.og = extractvalue %dx.types.ResRet.f32 %shs.os, 1',
        '  %shs.ob = extractvalue %dx.types.ResRet.f32 %shs.os, 2',
        '  %shs.oa = extractvalue %dx.types.ResRet.f32 %shs.os, 3',
        f'  %shs.own_in = fcmp fast ogt float {own_valid}, 0.000000e+00',
        f'  %shs.own_aok = fcmp fast ogt float {a_own}, 0.000000e+00',
        '  %shs.own_ok = and i1 %shs.own_in, %shs.own_aok',
        '  %shs.oth_in = fcmp fast ogt float %shs.ok, 0.000000e+00',
        '  %shs.oth_aok = fcmp fast ogt float %shs.oa, 0.000000e+00',
        '  %shs.oth_ok = and i1 %shs.oth_in, %shs.oth_aok',
        '  %shs.any = or i1 %shs.own_ok, %shs.oth_ok',
        '  %shs.w_own0 = select i1 %shs.oth_ok, float 5.000000e-01, float 1.000000e+00',
        '  %shs.w_own = select i1 %shs.own_ok, float %shs.w_own0, float 0.000000e+00',
        '  %shs.w_oth0 = select i1 %shs.own_ok, float 5.000000e-01, float 1.000000e+00',
        '  %shs.w_oth = select i1 %shs.oth_ok, float %shs.w_oth0, float 0.000000e+00',
        f'  %shs.r0 = fmul fast float {r_own}, %shs.w_own',
        '  %shs.r1 = fmul fast float %shs.or, %shs.w_oth',
        '  %shs.r = fadd fast float %shs.r0, %shs.r1',
        f'  %shs.g0 = fmul fast float {g_own}, %shs.w_own',
        '  %shs.g1 = fmul fast float %shs.og, %shs.w_oth',
        '  %shs.g = fadd fast float %shs.g0, %shs.g1',
        f'  %shs.b0 = fmul fast float {b_own}, %shs.w_own',
        '  %shs.b1 = fmul fast float %shs.ob, %shs.w_oth',
        '  %shs.b = fadd fast float %shs.b0, %shs.b1',
        f'  %shs.a0 = fmul fast float {a_own}, %shs.w_own',
        '  %shs.a1 = fmul fast float %shs.oa, %shs.w_oth',
        '  %shs.a2 = fadd fast float %shs.a0, %shs.a1',
        '  %shs.a = select i1 %shs.any, float %shs.a2, float -1.000000e+03',
    ]

    # Apply edits from bottom to top so earlier offsets stay valid!
    # Edit 4 (bottom): insert combine_lines right after own_rgba extraction and rewrite downstream uses.
    head, tail = ir[:m_samp.end()], ir[m_samp.end():]
    for old_reg, new_reg in zip(own_rgba, ('%shs.r', '%shs.g', '%shs.b', '%shs.a')):
        tail = re.sub(re.escape(old_reg) + r'(?![\w.])', new_reg, tail)
    ir = head + '\n' + '\n'.join(combine_lines) + tail

    # Edit 3: relax history entry gate to max(own_valid, %shs.ok).
    gate_repl = (
        f'  %shs.anyok = call float @dx.op.binary.f32(i32 35, float {own_valid}, float %shs.ok)\n'
        f'  {m_gate.group(1)} = fcmp fast ole float %shs.anyok, 0.000000e+00\n'
        f'{m_gate.group(2)}'
        f'  {m_gate.group(3)} = fcmp fast ogt float %shs.anyok, 0.000000e+00'
    )
    ir = ir[:m_gate.start()] + gate_repl + ir[m_gate.end():]

    # Edit 2: insert phi2 at end of merge2 phis.
    ir = ir[:m_m2.end()] + '\n' + phi2 + ir[m_m2.end():]

    # Edit 1b: insert phi1 at end of merge1 phis.
    phi1_pos = m_m1.end(2)
    ir = ir[:phi1_pos] + phi1 + '\n' + ir[phi1_pos:]

    # Edit 1a: insert other_lines right before `br label %lbl_merge1` in lbl_st.
    br_line = f'  br label %{lbl_merge1}'
    br_pos = ir.index(br_line, m_vp.start(), m_vp.end())
    ir = ir[:br_pos] + '\n'.join(other_lines) + '\n' + ir[br_pos:]
    return ir, 1


def build(original):
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        ir, count = shift_rays(ham.disassemble(original, work))
        ir, tiles = eye_tiles(ir)
        ir, _ = stereo_fog_right_plane(ir)
        ir, _ = motion_history(ir)
        ir, _ = stereo_history_sync(ir)
        container = ham.assemble(ir, work)
    if dc.dxil_hash(container) != container[4:20]:
        raise RuntimeError('validator output hash mismatch')
    return container, count, tiles


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--shaders', type=Path, required=True, help='original shaders named <fnv1a>.dxil')
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--only', nargs='*', help='optional hex shader hashes to build instead of the default table')
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    failed = 0
    items = [(int(h, 16), h) for h in args.only] if args.only else list(SHADERS.items())
    for key, name in items:
        source = args.shaders / ('%016x.dxil' % key)
        if not source.exists():
            print('MISSING %016x %s' % (key, name)); failed += 1; continue
        original = source.read_bytes()
        if ham.fnv1a(original) != key:
            raise RuntimeError('%s does not hash to its name' % source)
        try:
            patched, count, tiles = build(original)
        except Exception as error:
            print('FAILED %016x %s: %s' % (key, name, error)); failed += 1; continue
        (args.out / ('%016x.dxil' % key)).write_bytes(patched)
        print('OK %016x %s: %d ray component(s) shifted, %d eye tile value(s), %d -> %d bytes'
              % (key, name, count, tiles, len(original), len(patched)))
    return 1 if failed else 0


if __name__ == '__main__':
    sys.exit(main())
