"""2.5 engine stereo: one dispatch over both eyes must take each pixel's eye from the pixel, not from the camera
block it was dispatched with (2026-10-23, clouds dark and sharp in the left eye, soft and nearly gone in the
right, CPCHECKSKYLIGHTFOG.rdc).

The volumetric clouds march at half resolution in ONE dispatch over the side-by-side frame (event 42315 of the
capture, the twins' original 8a6c46c528ce5160). The ray already comes from the pixel's own half: x past the
half width is eye 2 and takes the right eye's inverse (b12 rows 109-112), else the left's (rows 89-92). But the
aerial-perspective lookup into the froxel fog volume (192 x 104 over the whole frame, each eye's half its own)
turns the pixel's eye-local position back into a frame position with the CAMERA's eye -- b1 row 53.x, 2 for
the right eye --

    u = ((kind == 2 ? W : 0) + x_eye) * 0.5 / W,  then clamped into the half u fell in

and the dispatch has one camera block, the right eye's (P20 -0.2428). Every left-eye cloud pixel read the
fog of the right eye's half at its own eye-local position, a different direction: the left eye's clouds lost
the haze in front of them (measured in the low-res cloud target: same shape, offset 186 px, the right eye
1.25x brighter, up to 1.9x on the dark parts; composited, the left eye's clouds changed the sky 6x more).
The second lookup in the same shader, after the march, takes the frame position directly and is right.

The twin compares the pixel's eye (the shader's own phi, `select i1 x > W/2, i32 2, i32 1` in the two-halves
branch and 1 outside it) with 2 instead of the camera's kind. In the mono branch the camera kind is 0 and the
pixel's eye 1: both compare false, so the mono path is the engine's.

The recipe is structural, so every quality of the march (and any other shader with the same lookup) is found
by scanning: `--shaders` is a folder of original compute shaders named <FNV-1a>.dxil
(extract_shader_cache.py --kind cs over engine\\staticshader_final.cache).

A second recipe (frame_world, 2026-11-06, the eyes different under water, differenteyesunderwater.rdc): a pass
drawn once over both eyes that rebuilds the world position with the frame camera's clip -> world (b12 rows
65-68) from an NDC over the whole frame takes, in the two-halves mode, the pixel's half and its eye's rows. The
same twin halves the underwater murk in every mode (underwater_clarity, UNDERWATER_CLARITY).

A third recipe (eye_derivative_position, 2026-11-25, a broad specular sheen on a wet wall in one eye only,
weirdReflection.rdc): a pass drawn once over both eyes that takes a surface normal from the screen derivatives of
a position built with the frame camera (the rain's G-buffer wetness, static ps 6ceb2ea336059978) takes, in the
two-halves mode, the pixel's half and its eye's clip -> world, so both eyes wet the same surface alike.

A fourth recipe (cell_side, 2026-12-01, a floor flashing white in either eye, artefactfloorwhite.rdc): the indirect
diffuse gather (static ps df2b39190d722b7b) takes the cell of its light-probe grid as int(sat(position * scale + offset)
* size), and a floor on a cell's border (z 132.0, the grid's 51.0 exactly) falls into the cell above or below it by the
rounding of each eye's reconstructed position (131.99998 and 132.00002). From the cell below, the walk over the probes
found nothing: no indirect light, and the reflections, normalised by it, at full brightness. The twin looks the cell up
CELL_SIDE metres along the surface's normal, the side it faces; the walk keeps the position itself.

Output:<FNV-1a of the original>.dxil signed containers for `stereo_eye\\` (Render/HiddenAreaShaders.cpp
group 9, CyberpunkVR_StereoEyePatch). `--shaders` may hold pixel shaders too (static_ps).

  py -3.13 -B stereo_eye_shaders.py --shaders DIR_WITH_ORIGINAL_DXIL --out OUT_DIR
"""
import argparse
import re
import struct
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'hidden_area_tests'))
import ham_shaders as ham          # disassemble / assemble / fnv1a / dxc + validator paths
import dxil_container as dc

HANDLE = re.compile(r'(?m)^  (%\d+) = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 2, i32 \d+, i32 (\d+), i1 false\)')
KIND_ROW = 53                      # b1 CameraShaderConsts +852 (2.51 lane 1): the camera's eye, 0 centre / 1 left / 2 right
KIND_LANE = 1
FRAME_ROW = 3                      # b0 row 3.x: the frame's full width


def cbv_handle(ir, register):
    found = [h for h, r in HANDLE.findall(ir) if int(r) == register]
    return found[0] if len(found) == 1 else None


def pixel_eye(ir):
    """The two-halves branch's eye of the pixel: phi i32 [ select(x > W/2, 2, 1) ], [ 1 ] -- one per shader."""
    sels = set(re.findall(r'(?m)^  (%\d+) = select i1 %\d+, i32 2, i32 1$', ir))
    phis = [p for p, s in re.findall(r'(?m)^  (%\d+) = phi i32 \[ (%\d+), %\d+ \], \[ 1, %\d+ \]$', ir) if s in sels]
    phis += [p for p, s in re.findall(r'(?m)^  (%\d+) = phi i32 \[ 1, %\d+ \], \[ (%\d+), %\d+ \]$', ir) if s in sels]
    return phis[0] if len(phis) == 1 else None


def eye_lookups(ir):
    """Every `kind == 2` that picks the right half's frame offset -- select(kind == 2, W + x, x) -- compares the
    pixel's eye instead. 0 sites for a shader without such a lookup."""
    if '!"cs"' not in ir:
        return ir, 0
    b1, b0 = cbv_handle(ir, 1), cbv_handle(ir, 0)
    if not b1 or not b0:
        return ir, 0
    loads = re.findall(r'(?m)^  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, '
                       r'%dx\.types\.Handle ' + re.escape(b1) + r', i32 ' + str(KIND_ROW) + r'\)', ir)
    widths = set()
    for load in re.findall(r'(?m)^  (%\d+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, '
                           r'%dx\.types\.Handle ' + re.escape(b0) + r', i32 ' + str(FRAME_ROW) + r'\)', ir):
        widths |= set(re.findall(r'(?m)^  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 ' + re.escape(load) + ', 0$', ir))
    sites = []
    for load in loads:
        for kind in re.findall(r'(?m)^  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 ' + re.escape(load) + r', ' + str(KIND_LANE) + '$', ir):
            for cmp in re.findall(r'(?m)^  (%\d+) = icmp eq i32 ' + re.escape(kind) + r', 2$', ir):
                for chosen, x in re.findall(r'(?m)^  %\d+ = select i1 ' + re.escape(cmp) + r', float (%\d+), float (%\d+)$', ir):
                    m = re.search(r'(?m)^  ' + re.escape(chosen) + r' = fadd fast float (%\d+), (%\d+)$', ir)
                    others = [o for o in m.groups() if o != x] if m and x in m.groups() else []
                    if len(others) == 1 and others[0] in widths:
                        sites.append((cmp, kind))
    if not sites:
        return ir, 0
    eye = pixel_eye(ir)
    if not eye:
        raise ValueError('eye lookup without the pixel eye phi')
    if ir.index('  ' + eye + ' = ') > min(ir.index('  ' + c + ' = ') for c, _ in sites):
        raise ValueError('pixel eye defined after the lookup')
    for cmp, kind in set(sites):
        ir, n = re.subn(r'(?m)^  ' + re.escape(cmp) + r' = icmp eq i32 ' + re.escape(kind) + r', 2$',
                        '  %s = icmp eq i32 %s, 2' % (cmp, eye), ir, count=1)
        if n != 1:
            raise ValueError('lookup %s not rewritten' % cmp)
    return ir, len(set(sites))


FRAME_WORLD_ROW = 65              # b12 SharedPixelConsts rows 65-68: the frame camera's clip -> world (NDC x, -NDC y,
EYE_WORLD_ROWS = (81, 101)         # depth, 1) -- 2.51 (+4 from 2.5): left eye (81-84) and right eye (101-104)
HALVES_ROW = 32                   # b0 row 32.x: the engine's two-halves (side by side) mode


def frame_world(ir):
    """A pass drawn once over both eyes that rebuilds its world position with the FRAME's clip -> world.

    The underwater volume (static ps 4145873fbf34bf87, differenteyesunderwater.rdc event 44008: one fullscreen
    draw into a 1536 x 830 target over the whole side-by-side frame) takes the pixel's NDC over the whole frame
    and b12 rows 65-68 -- the stereo centre over the union of both lens windows. A left-eye pixel at its own NDC
    u lands at u/2 - 1/2 of the union: its ray up to 0.84 in tangent off the eye's, the fog distance and the depth
    under the surface from a wrong point, mirrored in the other eye. Then the camera's near-plane point is built
    from the frame's uv the same way.

    In the two-halves mode the twin takes x within the pixel's half, that eye's rows (77-80 left, 97-100 right,
    the same form: verified on the capture, the eye positions 32 mm either side of the centre and the window
    shifts -+0.2685 along the right axis) and, for the near-plane point, the frame uv whose centre ray is the
    eye's ray (rows 65 and 68 against the eye's rows 0 and 3). Off the mode the shader is the engine's."""
    b0, b12 = cbv_handle(ir, 0), cbv_handle(ir, 12)
    if not b0 or not b12 or re.search(r'cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' + re.escape(b0) +
                                      r', i32 ' + str(HALVES_ROW) + r'\)', ir):
        return ir, 0
    F = '%dx.types.CBufRet.f32'
    loads = []
    for k in range(4):
        found = re.findall(r'(?m)^  (%\d+) = call ' + re.escape(F) + r' @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, '
                           r'%dx\.types\.Handle ' + re.escape(b12) + r', i32 ' + str(FRAME_WORLD_ROW + k) + r'\)', ir)
        if len(found) != 1:
            return ir, 0
        loads.append(found[0])

    def comp(load, c):
        found = re.findall(r'(?m)^  (%\d+) = extractvalue ' + re.escape(F) + ' ' + re.escape(load) + ', %d$' % c, ir)
        if len(found) != 1:
            raise ValueError('row component %s.%d' % (load, c))
        return found[0]

    def one(pattern, what):
        found = re.findall(pattern, ir)
        if len(found) != 1:
            raise ValueError(what)
        return found[0]
    # ndc.x = ((X + 0.5) / W) * 2 - 1 with X the pixel in the frame, W the frame width; used against row 65.x
    row0x = comp(loads[0], 0)
    ndc = one(r'(?m)^  %\d+ = fmul fast float ' + re.escape(row0x) + r', (%\d+)$', 'ndc x against row 65.x')
    twice = one(r'(?m)^  ' + re.escape(ndc) + r' = fadd fast float (%\d+), -1\.000000e\+00$', 'ndc x - 1')
    uv = one(r'(?m)^  ' + re.escape(twice) + r' = fmul fast float (%\d+), 2\.000000e\+00$', 'uv x * 2')
    centred, width = one(r'(?m)^  ' + re.escape(uv) + r' = fdiv fast float (%\d+), (%\d+)$', 'uv x')
    x = one(r'(?m)^  ' + re.escape(centred) + r' = fadd fast float (%\d+), 5\.000000e-01$', 'pixel centre')
    near_u = one(r'(?m)^  (%\d+) = fdiv fast float ' + re.escape(x) + ', ' + re.escape(width) + '$', 'near-plane uv')
    for value in (ndc, near_u):
        uses = re.findall(r'(?m)^  %\d+ = .*' + re.escape(value) + r'\b', ir)
        if not uses:
            raise ValueError('%s unused' % value)
    q = '%sw.'
    head = [
        '  %smode = call %%dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %%dx.types.Handle %s, i32 %d)' % (q, b0, HALVES_ROW),
        '  %son = extractvalue %%dx.types.CBufRet.i32 %smode, 0' % (q, q),
        '  %ssbs = icmp ne i32 %son, 0' % (q, q),
        '  %shalf = fmul fast float %s, 5.000000e-01' % (q, width),
        '  %sright = fcmp fast oge float %s, %shalf' % (q, x, q),
        '  %soff = select i1 %sright, float %shalf, float 0.000000e+00' % (q, q, q),
        '  %slx = fsub fast float %s, %soff' % (q, x, q),
        '  %slc = fadd fast float %slx, 5.000000e-01' % (q, q),
        '  %slu = fdiv fast float %slc, %shalf' % (q, q, q),
        '  %sl2 = fmul fast float %slu, 2.000000e+00' % (q, q),
        '  %sndc = fadd fast float %sl2, -1.000000e+00' % (q, q),
        '  %sx = select i1 %ssbs, float %sndc, float %s' % (q, q, q, ndc),
        '  %seye = select i1 %sright, i32 %d, i32 %d' % (q, q, EYE_WORLD_ROWS[1], EYE_WORLD_ROWS[0]),
        '  %srow0 = select i1 %ssbs, i32 %seye, i32 %d' % (q, q, q, FRAME_WORLD_ROW),
        '  %srow1 = add i32 %srow0, 1' % (q, q),
        '  %srow2 = add i32 %srow0, 2' % (q, q),
        '  %srow3 = add i32 %srow0, 3' % (q, q),
    ]
    row0 = [comp(loads[0], c) for c in range(3)]
    row3 = [comp(loads[3], c) for c in range(3)]
    tail = [
        '  %sc0 = call %s @dx.op.cbufferLoadLegacy.f32(i32 59, %%dx.types.Handle %s, i32 %d)' % (q, F, b12, FRAME_WORLD_ROW),
        '  %sc3 = call %s @dx.op.cbufferLoadLegacy.f32(i32 59, %%dx.types.Handle %s, i32 %d)' % (q, F, b12, FRAME_WORLD_ROW + 3),
    ]
    for c, axis in enumerate('xyz'):
        tail += [
            '  %sc0%s = extractvalue %s %sc0, %d' % (q, axis, F, q, c),
            '  %sc3%s = extractvalue %s %sc3, %d' % (q, axis, F, q, c),
            '  %sh%s = fmul fast float %s, %sx' % (q, axis, row0[c], q),
            '  %sd%s = fadd fast float %sh%s, %s' % (q, axis, q, axis, row3[c]),
            '  %se%s = fsub fast float %sd%s, %sc3%s' % (q, axis, q, axis, q, axis),
        ]
    tail += [
        '  %snum = call float @dx.op.dot3.f32(i32 55, float %sex, float %sey, float %sez, float %sc0x, float %sc0y, float %sc0z)'
        % ((q,) * 7),
        '  %sden = call float @dx.op.dot3.f32(i32 55, float %sc0x, float %sc0y, float %sc0z, float %sc0x, float %sc0y, float %sc0z)'
        % ((q,) * 7),
        '  %sxc = fdiv fast float %snum, %sden' % (q, q, q),
        '  %suc1 = fadd fast float %sxc, 1.000000e+00' % (q, q),
        '  %suc = fmul fast float %suc1, 5.000000e-01' % (q, q),
        '  %su = select i1 %ssbs, float %suc, float %s' % (q, q, q, near_u),
    ]
    lines = ir.split('\n')
    # uses first, while the original names still mean only themselves
    for i, line in enumerate(lines):
        if line.startswith('  ') and ' = ' in line:
            name, rest = line.split(' = ', 1)
            if name.strip() in (ndc, near_u):
                continue
            rest = re.sub(re.escape(ndc) + r'\b', q + 'x', rest)
            rest = re.sub(re.escape(near_u) + r'\b', q + 'u', rest)
            lines[i] = name + ' = ' + rest
    for k, load in enumerate(loads):
        at = next(i for i, l in enumerate(lines) if l.startswith('  %s = ' % load))
        lines[at], n = re.subn(r'i32 %d\)' % (FRAME_WORLD_ROW + k), 'i32 %srow%d)' % (q, k), lines[at])
        if n != 1:
            raise ValueError('row %d load not rewritten' % (FRAME_WORLD_ROW + k))
    at = next(i for i, l in enumerate(lines) if l.startswith('  %s = ' % ndc))
    if at > next(i for i, l in enumerate(lines) if l.startswith('  %s = ' % loads[0])):
        raise ValueError('ndc x defined after the matrix load')
    lines[at + 1:at + 1] = head
    at = next(i for i, l in enumerate(lines) if l.startswith('  %s = ' % near_u))
    if at < next(i for i, l in enumerate(lines) if l.startswith('  %s = ' % loads[3])):
        raise ValueError('near-plane uv before the matrix loads')
    lines[at + 1:at + 1] = tail
    return '\n'.join(lines), 1


UNDERWATER_CLARITY = 0.5         # the murk's optical depth and its darkening with depth, of the engine's (2026-11-06)


def underwater_clarity(ir):
    """Half the murk under water (halved, 2026-11-06). The volume's target feeds the composite
    (static ps 01e26a036e75187d): x is the fog's distance term, in-scattering 1 - exp(-x * density) towards the
    water's colour, and y the depth under the surface, the per-channel darkening saturate(z * y / extinction) --
    the composite's only uses of both. Both are scaled here, so the water lets twice as far through; its blur,
    which follows the in-scattering, eases with it. z (near the surface) and w (the surface line) are left."""
    for channel in (0, 1):
        m = re.search(r'(?m)^  call void @dx\.op\.storeOutput\.f32\(i32 5, i32 0, i32 0, i8 ' + str(channel) +
                      r', float (%\d+)\)(?:  ;[^\n]*)?$', ir)
        if not m:
            raise ValueError('underwater output %d' % channel)
        scaled = '%%uc.%d' % channel
        line = m.group(0)
        ir = ir.replace(line, '  %s = fmul fast float %s, %s\n%s' % (scaled, m.group(1), ham.lit(UNDERWATER_CLARITY),
                                                                   line.replace(m.group(1) + ')', scaled + ')')), 1)
    return ir


UNION_RAY_ROWS = (21, 22)         # b12 rows 21/22: the frame camera's right / up over its tangents (world axes)
FRAME_TEXEL_ROW = 27              # b12 row 27.zw: 1 / the frame's width and height
FRAME_WIDTH_ROW = 3               # b0 row 3.x: the frame's full width


def eye_derivative_position(ir):
    """A pass drawn once over both eyes that takes a surface normal from the screen derivatives of a position built
    with the FRAME camera.

    The rain's G-buffer wetness (static ps 6ceb2ea336059978, weirdReflection.rdc event 34198: one fullscreen draw
    over the side-by-side frame) rebuilds a camera-relative position as ray(ndc) * linear depth -- ndc over the
    whole frame (b12 row 27.zw), the ray from the union camera's right / up (rows 21-22) -- and takes its normal
    from the cross of the coarse x / y derivatives. A left-eye pixel at its own NDC u lands at u/2 - 1/2 of the
    union, so the same wall came out tilted one way in one eye and the other way in the other: its wetness, and
    with it the roughness the pass writes into the G-buffer (RT2.y), differed per eye (left 0.26 / right 0.004 at
    the same point) and a broad specular sheen showed in one eye only. The world position the pass also builds
    (the ripples' uv) already takes the pixel's half and its eye's rows.

    In the two-halves mode the twin takes x within the pixel's half and that eye's clip -> world (b12 rows 77-80
    left, 97-100 right: NDC x, -NDC y, depth, 1, checked on the capture by reprojecting the left eye into the right
    to 0 px) and hands the derivatives the eye-relative position

        (A.xyz * B.w - B.xyz * A.w) / (B.w * (A.w + B.w * depth)),  A = row0 * x + row1 * y + row3,  B = row2

    (the world position minus the eye, B.xyz / B.w, without the subtraction of two ~1 km values). Both eyes then
    take the same normal from the same surface. Off the mode the shader is the engine's."""
    b0, b12 = cbv_handle(ir, 0), cbv_handle(ir, 12)
    if not b0 or not b12:
        return ir, 0
    F = '%dx.types.CBufRet.f32'

    def load(handle, row):
        found = re.findall(r'(?m)^  (%\d+) = call ' + re.escape(F) + r' @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, '
                           r'%dx\.types\.Handle ' + re.escape(handle) + r', i32 ' + str(row) + r'\)', ir)
        return found[0] if len(found) == 1 else None

    def comp(ld, c):
        found = re.findall(r'(?m)^  (%\d+) = extractvalue ' + re.escape(F) + ' ' + re.escape(ld) + ', %d$' % c, ir)
        return found[0] if len(found) == 1 else None

    right, up, texel = load(b12, UNION_RAY_ROWS[0]), load(b12, UNION_RAY_ROWS[1]), load(b12, FRAME_TEXEL_ROW)
    if not right or not up or not texel:
        return ir, 0
    derivs = re.findall(r'(?m)^  %\d+ = call float @dx\.op\.unary\.f32\(i32 (83|84), float (%\d+)\)', ir)
    xs = [v for op, v in derivs if op == '83']
    ys = [v for op, v in derivs if op == '84']
    if len(xs) != 3 or sorted(xs) != sorted(ys):
        return ir, 0
    # the y NDC (negated) against row 22.x, the x NDC against row 21.x, and the pixel x it came from
    up_x, right_x = comp(up, 0), comp(right, 0)
    if not up_x or not right_x:
        return ir, 0
    m = re.search(r'(?m)^  %\d+ = call float @dx\.op\.tertiary\.f32\(i32 46, float ' + re.escape(up_x) + r', float (%\d+), float %\d+\)', ir)
    n = re.search(r'(?m)^  %\d+ = fmul fast float (%\d+), ' + re.escape(right_x) + '$', ir)
    if not m or not n:
        raise ValueError('ray rows without their NDC')
    ny, nx = m.group(1), n.group(1)
    # nx = (x + 0.5) * 2 * texel.z - 1: the pixel x
    def one(pattern, what):
        found = re.findall(pattern, ir)
        if len(found) != 1:
            raise ValueError(what)
        return found[0]
    scaled = one(r'(?m)^  ' + re.escape(nx) + r' = fadd fast float (%\d+), -1\.000000e\+00$', 'ndc x - 1')
    twice = one(r'(?m)^  ' + re.escape(scaled) + r' = fmul fast float (%\d+), %\d+$', 'ndc x scale')
    centred = one(r'(?m)^  ' + re.escape(twice) + r' = fmul fast float (%\d+), 2\.000000e\+00$', 'ndc x * 2')
    px = one(r'(?m)^  ' + re.escape(centred) + r' = fadd fast float (%\d+), 5\.000000e-01$', 'pixel centre')
    # the raw depth: the one row 26.x scales into the linear depth
    lin = load(b12, 26)
    lin_x = comp(lin, 0) if lin else None
    if not lin_x:
        raise ValueError('no depth linearisation')
    depth = one(r'(?m)^  %\d+ = fmul fast float ' + re.escape(lin_x) + r', (%\d+)$', 'raw depth')
    q = '%we.'
    code = [
        '  %smode = call %%dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %%dx.types.Handle %s, i32 %d)' % (q, b0, HALVES_ROW),
        '  %son = extractvalue %%dx.types.CBufRet.i32 %smode, 0' % (q, q),
        '  %ssbs = icmp ne i32 %son, 0' % (q, q),
        '  %sfw = call %s @dx.op.cbufferLoadLegacy.f32(i32 59, %%dx.types.Handle %s, i32 %d)' % (q, F, b0, FRAME_WIDTH_ROW),
        '  %sw = extractvalue %s %sfw, 0' % (q, F, q),
        '  %shalf = fmul fast float %sw, 5.000000e-01' % (q, q),
        '  %sright = fcmp fast oge float %s, %shalf' % (q, px, q),
        '  %soff = select i1 %sright, float %shalf, float 0.000000e+00' % (q, q, q),
        '  %slx = fsub fast float %s, %soff' % (q, px, q),
        '  %slc = fadd fast float %slx, 5.000000e-01' % (q, q),
        '  %slu = fdiv fast float %slc, %shalf' % (q, q, q),
        '  %sl2 = fmul fast float %slu, 2.000000e+00' % (q, q),
        '  %sex = fadd fast float %sl2, -1.000000e+00' % (q, q),
        '  %srow0 = select i1 %sright, i32 %d, i32 %d' % (q, q, EYE_WORLD_ROWS[1], EYE_WORLD_ROWS[0]),
    ]
    for k in range(1, 4):
        code.append('  %srow%d = add i32 %srow0, %d' % (q, k, q, k))
    for k in range(4):
        code.append('  %sr%d = call %s @dx.op.cbufferLoadLegacy.f32(i32 59, %%dx.types.Handle %s, i32 %srow%d)' % (q, k, F, b12, q, k))
        for c, axis in enumerate('xyzw'):
            code.append('  %sr%d%s = extractvalue %s %sr%d, %d' % (q, k, axis, F, q, k, c))
    for axis in 'xyzw':
        code += [
            '  %sa0%s = fmul fast float %sr0%s, %sex' % (q, axis, q, axis, q),
            '  %sa1%s = call float @dx.op.tertiary.f32(i32 46, float %sr1%s, float %s, float %sa0%s)' % (q, axis, q, axis, ny, q, axis),
            '  %sa%s = fadd fast float %sa1%s, %sr3%s' % (q, axis, q, axis, q, axis),
        ]
    code += [
        '  %sbd = fmul fast float %sr2w, %s' % (q, q, depth),
        '  %sden0 = fadd fast float %saw, %sbd' % (q, q, q),
        '  %sden = fmul fast float %sden0, %sr2w' % (q, q, q),
    ]
    for axis in 'xyz':
        code += [
            '  %sn0%s = fmul fast float %sa%s, %sr2w' % (q, axis, q, axis, q),
            '  %sn1%s = fmul fast float %sr2%s, %saw' % (q, axis, q, axis, q),
            '  %snum%s = fsub fast float %sn0%s, %sn1%s' % (q, axis, q, axis, q, axis),
            '  %sp%s = fdiv fast float %snum%s, %sden' % (q, axis, q, axis, q),
        ]
    originals = []
    for v in xs:
        if v not in originals:
            originals.append(v)
    # which original is x / y / z: the one built from row 21.x / .y / .z
    order = []
    for c in range(3):
        rc = comp(right, c)
        hit = [v for v in originals if re.search(r'(?m)^  ' + re.escape(v) + r' = fmul fast float (%\d+), %\d+$', ir) and
               _built_from(ir, v, rc)]
        if len(hit) != 1:
            raise ValueError('position component %d' % c)
        order.append(hit[0])
    for v, axis in zip(order, 'xyz'):
        code.append('  %ss%s = select i1 %ssbs, float %sp%s, float %s' % (q, axis, q, q, axis, v))
    lines = ir.split('\n')
    first = min(i for i, l in enumerate(lines) if re.search(r'@dx\.op\.unary\.f32\(i32 8[34], ', l))
    for i, l in enumerate(lines):
        mm = re.search(r'@dx\.op\.unary\.f32\(i32 (83|84), float (%\d+)\)', l)
        if mm and mm.group(2) in order:
            lines[i] = l.replace('float %s)' % mm.group(2), 'float %ss%s)' % (q, 'xyz'[order.index(mm.group(2))]))
    lines[first:first] = code
    return '\n'.join(lines), 1


CELL_SIDE = 2e-3                  # metres along the normal (the positions' rounding is 0.02-0.05 mm)


def cell_side(ir):
    """The probe grid's cell looked up CELL_SIDE along the surface's normal: the engine's int(sat(p * scale + offset) *
    size) into a 3D texture, the normal being the shader's own (a fetched vector normalized by rsqrt of its dot3)."""
    value = r'(%[\w.]+)'
    cell = re.search(
        r'(?m)' + ''.join(r'^  %s = call float @dx\.op\.unary\.f32\(i32 7, float %s\)[^\n]*\n' % (value, value) for _ in range(3))
        + r'^  %s = uitofp i32 %%[\w.]+ to float\n' % value
        + ''.join(r'^  %s = fmul fast float %s, %s\n' % (value, value, value) for _ in range(3))
        + ''.join(r'^  %s = fptosi float %s to i32\n' % (value, value) for _ in range(3))
        + r'^  %[\w.]+ = call %dx\.types\.ResRet\.i32 @dx\.op\.textureLoad\.i32\(i32 66, %dx\.types\.Handle %[\w.]+, i32 0, '
        + r'i32 %s, i32 %s, i32 %s, ' % (value, value, value), ir)
    if not cell:
        return ir, 0
    g = cell.groups()
    sats, coords, size = (g[0], g[2], g[4]), (g[1], g[3], g[5]), g[6]
    muls, ints, loads = ((g[7], g[8], g[9]), (g[10], g[11], g[12]), (g[13], g[14], g[15])), (g[16:18], g[18:20], g[20:22]), g[22:25]
    if any(m[1] != s or m[2] != size for m, s in zip(muls, sats)) or any(i[1] != m[0] for i, m in zip(ints, muls)) \
            or loads != tuple(i[0] for i in ints):
        return ir, 0
    define = lambda v: re.search(r'(?m)^  ' + re.escape(v) + r' = (.*)$', ir)
    scales = []
    for c in coords:
        add = re.match(r'fadd fast float %s, %s$' % (value, value), define(c).group(1))
        mul = add and re.match(r'fmul fast float %s, %s$' % (value, value), define(add.group(1)).group(1))
        scale = mul and define(mul.group(1))
        if not scale or 'extractvalue %dx.types.CBufRet.f32' not in scale.group(1):
            return ir, 0
        scales.append(mul.group(1))
    before = ir[:cell.start()]
    normal = None
    for m in re.finditer(r'(?m)^  %s = call float @dx\.op\.unary\.f32\(i32 25, float %s\)[^\n]*\n' % (value, value)
                         + ''.join(r'^  %s = fmul fast float %s, \1\n' % (value, value) for _ in range(3)), before):
        normal = (m.group(3), m.group(5), m.group(7))
    if normal is None:
        return ir, 0
    code = []
    for axis, c, scale, n in zip('xyz', coords, scales, normal):
        code += ['  %%cs.s%s = fmul fast float %s, %s' % (axis, n, scale),
                 '  %%cs.o%s = fmul fast float %%cs.s%s, %s' % (axis, axis, '0x%016X' % CELL_SIDE_BITS),
                 '  %%cs.c%s = fadd fast float %s, %%cs.o%s' % (axis, c, axis)]
    patched = cell.group(0)
    for s, c, axis in zip(sats, coords, 'xyz'):
        patched = patched.replace('  %s = call float @dx.op.unary.f32(i32 7, float %s)' % (s, c),
                                  '  %s = call float @dx.op.unary.f32(i32 7, float %%cs.c%s)' % (s, axis))
    return before + '\n'.join(code) + '\n' + patched + ir[cell.end():], 1


# LLVM writes a float constant as the double of the float's value
CELL_SIDE_BITS = struct.unpack('<Q', struct.pack('<d', struct.unpack('<f', struct.pack('<f', CELL_SIDE))[0]))[0]


def _renumber_unnamed(ir):
    start, end = ham.function_body(ir)
    body = ir[start:end]
    lines = body.splitlines()
    old_to_new = {'0': '0'}
    nxt = 1
    for line in lines:
        m = re.match(r'^; <label>:(\d+)', line)
        if m:
            old_to_new[m.group(1)] = str(nxt)
            nxt += 1
            continue
        m = re.match(r'^  %(\d+) = ', line)
        if m:
            old_to_new[m.group(1)] = str(nxt)
            nxt += 1
    def repl(m):
        return '%' + old_to_new.get(m.group(1), m.group(1))
    out = []
    for line in lines:
        m = re.match(r'^(; <label>:)(\d+)(.*)$', line)
        if m:
            out.append(m.group(1) + old_to_new.get(m.group(2), m.group(2)) + re.sub(r'(?<![\w.])%(\d+)\b', repl, m.group(3)))
        else:
            out.append(re.sub(r'(?<![\w.])%(\d+)\b', repl, line))
    return ir[:start] + '\n'.join(out) + ir[end:]


def opt_tetra_probes(ir):
    """Lossless optimizations for the GI tetrahedral light-probe gather (9f2bc696899b39a7 checkerboard and
    812d405a279b6e85 full-res):
    1. Replace the 2-element stack alloca [2 x i32] with a 1-bit select.
    2. Vectorize the 9 scalar 4-byte Tetra [9 x float] bufferLoads inside the walk loop into 3 loads (4+4+1).
    3. Fuse the 4x duplicate sqrt(dot(P-v)) + rsqrt(dot(v-P)) into 4x single NaN-safe rsqrt (dist = d2 * rsqrt).
    4. Cut LitProbe ambient-cube bufferLoads in half (24 -> 12 max) by selecting the 3 active axis faces (+/-X,
       +/-Y, +/-Z) via runtime byte offset from normal sign (the other 3 faces always had weight 0.0), and skip
       all 3 loads for any tetrahedron vertex whose visibility/barycentric weight is 0.0."""
    if '%struct.LitProbe' not in ir or '%struct.Tetra' not in ir:
        return ir, 0
    changed = 0

    # 1. Eliminate alloca [2 x i32] -> 1-bit select
    m_alloca = re.search(r'(?m)^  (%\d+) = alloca \[2 x i32\], align 4\n', ir)
    if m_alloca:
        av = m_alloca.group(1)
        m_st = re.search(
            r'(?m)^  (%\d+) = getelementptr inbounds \[2 x i32\], \[2 x i32\]\* ' + re.escape(av) + r', i32 0, i32 0\n'
            r'  store i32 (%\d+), i32\* \1, align 4\n'
            r'  (%\d+) = getelementptr inbounds \[2 x i32\], \[2 x i32\]\* ' + re.escape(av) + r', i32 0, i32 1\n'
            r'  store i32 (%\d+), i32\* \3, align 4\n', ir)
        m_ld = re.search(
            r'(?m)^  (%\d+) = getelementptr \[2 x i32\], \[2 x i32\]\* ' + re.escape(av) + r', i32 0, i32 (%\d+)\n'
            r'  (%\d+) = load i32, i32\* \1, align 4[^\n]*\n', ir)
        if m_st and m_ld:
            v0, v1, idx, dst = m_st.group(2), m_st.group(4), m_ld.group(2), m_ld.group(3)
            ir = ir.replace(m_ld.group(0), f'  %gi.hi = icmp ne i32 {idx}, 0\n  {dst} = select i1 %gi.hi, i32 {v1}, i32 {v0}\n', 1)
            ir = ir.replace(m_st.group(0), '', 1)
            ir = ir.replace(m_alloca.group(0), '', 1)
            changed += 1

    # 2. Vectorize 9 scalar bufferLoad.f32 on Tetra [9 x float] -> 3 loads (offsets 0, 16, 32)
    pat9 = ''
    for off in range(0, 36, 4):
        if off == 0:
            pat9 += (r'(?m)^  (%\d+) = call %dx\.types\.ResRet\.f32 @dx\.op\.bufferLoad\.f32\(i32 68, '
                     r'%dx\.types\.Handle (%\d+), i32 (%\d+), i32 0\)[^\n]*\n'
                     r'  (%\d+) = extractvalue %dx\.types\.ResRet\.f32 \1, 0\n')
        else:
            pat9 += (r'  (%\d+) = call %dx\.types\.ResRet\.f32 @dx\.op\.bufferLoad\.f32\(i32 68, '
                     r'%dx\.types\.Handle \2, i32 \3, i32 ' + str(off) + r'\)[^\n]*\n'
                     r'  (%\d+) = extractvalue %dx\.types\.ResRet\.f32 %\d+, 0\n')
    m9 = re.search(pat9, ir)
    if m9:
        th, tidx = m9.group(2), m9.group(3)
        vals = [m9.group(4)] + [m9.group(4 + 2 * k) for k in range(1, 9)]
        vec3 = '\n'.join([
            f'  %tet.m0 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle {th}, i32 {tidx}, i32 0)',
            f'  {vals[0]} = extractvalue %dx.types.ResRet.f32 %tet.m0, 0',
            f'  {vals[1]} = extractvalue %dx.types.ResRet.f32 %tet.m0, 1',
            f'  {vals[2]} = extractvalue %dx.types.ResRet.f32 %tet.m0, 2',
            f'  {vals[3]} = extractvalue %dx.types.ResRet.f32 %tet.m0, 3',
            f'  %tet.m1 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle {th}, i32 {tidx}, i32 16)',
            f'  {vals[4]} = extractvalue %dx.types.ResRet.f32 %tet.m1, 0',
            f'  {vals[5]} = extractvalue %dx.types.ResRet.f32 %tet.m1, 1',
            f'  {vals[6]} = extractvalue %dx.types.ResRet.f32 %tet.m1, 2',
            f'  {vals[7]} = extractvalue %dx.types.ResRet.f32 %tet.m1, 3',
            f'  %tet.m2 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle {th}, i32 {tidx}, i32 32)',
            f'  {vals[8]} = extractvalue %dx.types.ResRet.f32 %tet.m2, 0',
        ]) + '\n'
        ir = ir[:m9.start()] + vec3 + ir[m9.end():]
        changed += 1

    # 3. Fuse 4x sqrt(dot(P - v)) + 4x rsqrt(dot(v - P)) into 4x single NaN-safe rsqrt
    # Match the 4 consecutive length blocks followed by 4 consecutive normalize+dot(N, dir) blocks
    sq_pat = (
        r'  (%\d+) = fsub fast float (%\d+), (%\d+)\n'
        r'  (%\d+) = fsub fast float (%\d+), (%\d+)\n'
        r'  (%\d+) = fsub fast float (%\d+), (%\d+)\n'
        r'  (%\d+) = fmul fast float \1, \1\n'
        r'  (%\d+) = fmul fast float \4, \4\n'
        r'  (%\d+) = fadd fast float \11, \10\n'
        r'  (%\d+) = fmul fast float \7, \7\n'
        r'  (%\d+) = fadd fast float \12, \13\n'
        r'  (%\d+) = call float @dx\.op\.unary\.f32\(i32 24, float \14\)[^\n]*\n'
    )
    rsq_pat = (
        r'  (%\d+) = fsub fast float (%\d+), (%\d+)\n'
        r'  (%\d+) = fsub fast float (%\d+), (%\d+)\n'
        r'  (%\d+) = fsub fast float (%\d+), (%\d+)\n'
        r'  (%\d+) = call float @dx\.op\.dot3\.f32\(i32 55, float \1, float \4, float \7, float \1, float \4, float \7\)[^\n]*\n'
        r'  (%\d+) = call float @dx\.op\.unary\.f32\(i32 25, float \10\)[^\n]*\n'
        r'  (%\d+) = fmul fast float \11, \1\n'
        r'  (%\d+) = fmul fast float \11, \4\n'
        r'  (%\d+) = fmul fast float \11, \7\n'
        r'  (%\d+) = call float @dx\.op\.dot3\.f32\(i32 55, float (%\d+), float (%\d+), float (%\d+), float \12, float \13, float \14\)[^\n]*\n'
    )
    sq_matches = list(re.finditer(r'(?m)^' + sq_pat, ir))
    rsq_matches = list(re.finditer(r'(?m)^' + rsq_pat, ir))
    if len(sq_matches) >= 4 and len(rsq_matches) == 4 and sq_matches[-1].end() == rsq_matches[0].start():
        sq4 = sq_matches[-4:]
        eps = ham.lit(1e-12)
        fused = []
        for k, (sm, rm) in enumerate(zip(sq4, rsq_matches)):
            # Verify P and v match
            px, py, pz = sm.group(2), sm.group(5), sm.group(8)
            vx, vy, vz = sm.group(3), sm.group(6), sm.group(9)
            dist_v = sm.group(15)
            ndot_v, nx, ny, nz = rm.group(15), rm.group(16), rm.group(17), rm.group(18)
            if (rm.group(2), rm.group(5), rm.group(8)) != (vx, vy, vz) or (rm.group(3), rm.group(6), rm.group(9)) != (px, py, pz):
                fused = None
                break
            fused += [
                f'  %fd.ux{k} = fsub fast float {vx}, {px}',
                f'  %fd.uy{k} = fsub fast float {vy}, {py}',
                f'  %fd.uz{k} = fsub fast float {vz}, {pz}',
                f'  %fd.d2_{k} = call float @dx.op.dot3.f32(i32 55, float %fd.ux{k}, float %fd.uy{k}, float %fd.uz{k}, float %fd.ux{k}, float %fd.uy{k}, float %fd.uz{k})',
                f'  %fd.ds{k} = call float @dx.op.binary.f32(i32 35, float %fd.d2_{k}, float {eps})',
                f'  %fd.inv{k} = call float @dx.op.unary.f32(i32 25, float %fd.ds{k})',
                f'  {dist_v} = fmul fast float %fd.d2_{k}, %fd.inv{k}',
                f'  %fd.dx{k} = fmul fast float %fd.inv{k}, %fd.ux{k}',
                f'  %fd.dy{k} = fmul fast float %fd.inv{k}, %fd.uy{k}',
                f'  %fd.dz{k} = fmul fast float %fd.inv{k}, %fd.uz{k}',
                f'  {ndot_v} = call float @dx.op.dot3.f32(i32 55, float {nx}, float {ny}, float {nz}, float %fd.dx{k}, float %fd.dy{k}, float %fd.dz{k})',
            ]
        if fused:
            ir = ir[:sq4[0].start()] + '\n'.join(fused) + '\n' + ir[rsq_matches[3].end():]
            changed += 1

    # 4. Cut LitProbe 6-face ambient-cube loads in half (24 -> 12 max) + weight > 0 early skip per vertex
    m_nw = re.search(
        r'(?m)^  (%\d+) = call float @dx\.op\.binary\.f32\(i32 35, float (%\d+), float 0\.000000e\+00\)[^\n]*\n'
        r'  (%\d+) = call float @dx\.op\.binary\.f32\(i32 35, float (%\d+), float 0\.000000e\+00\)[^\n]*\n'
        r'  (%\d+) = call float @dx\.op\.binary\.f32\(i32 35, float (%\d+), float 0\.000000e\+00\)[^\n]*\n'
        r'  (%\d+) = fmul fast float \1, \1\n'
        r'  (%\d+) = fmul fast float \3, \3\n'
        r'  (%\d+) = fmul fast float \5, \5\n'
        r'  (%\d+) = fsub fast float -0\.000000e\+00, \2\n'
        r'  (%\d+) = fsub fast float -0\.000000e\+00, \4\n'
        r'  (%\d+) = fsub fast float -0\.000000e\+00, \6\n'
        r'  (%\d+) = call float @dx\.op\.binary\.f32\(i32 35, float \10, float 0\.000000e\+00\)[^\n]*\n'
        r'  (%\d+) = call float @dx\.op\.binary\.f32\(i32 35, float \11, float 0\.000000e\+00\)[^\n]*\n'
        r'  (%\d+) = call float @dx\.op\.binary\.f32\(i32 35, float \12, float 0\.000000e\+00\)[^\n]*\n'
        r'  (%\d+) = fmul fast float \13, \13\n'
        r'  (%\d+) = fmul fast float \14, \14\n'
        r'  (%\d+) = fmul fast float \15, \15\n', ir)
    if m_nw:
        nx, ny, nz = m_nw.group(2), m_nw.group(4), m_nw.group(6)
        # Find the enclosing block label (e.g. %1723)
        pre_lbls = re.findall(r'(?m)^(?:; <label>:(\d+)|([A-Za-z_.$][\w.$]*):)', ir[:m_nw.start()])
        eval_blk = pre_lbls[-1][0] or pre_lbls[-1][1]
        # Match each of the 4 6-face LitProbe blocks right after m_nw
        # Each probe block starts with bufferLoad(..., offset 0) and ends with 3 fmuls by wk (+ 3 fadds for k>0)
        lp_face_re = re.compile(
            r'(?m)^  %\d+ = call %dx\.types\.ResRet\.i32 @dx\.op\.bufferLoad\.i32\(i32 68, %dx\.types\.Handle (%\d+), i32 (%\d+), i32 0\)[^\n]*\n'
            r'(?:  [^\n]+\n){70,82}?'
            r'  (%\d+) = fmul fast float %\d+, (%\d+)\n'
            r'  (%\d+) = fmul fast float %\d+, \4\n'
            r'  (%\d+) = fmul fast float %\d+, \4\n'
            r'(?:  (%\d+) = fadd fast float (?:\3, (%\d+)|(%\d+), \3)\n'
            r'  (%\d+) = fadd fast float (?:\5, (%\d+)|(%\d+), \5)\n'
            r'  (%\d+) = fadd fast float (?:\6, (%\d+)|(%\d+), \6)\n)?')
        tail_txt = ir[m_nw.end():]
        p_matches = list(lp_face_re.finditer(tail_txt))
        if len(p_matches) == 4:
            # Verify all 4 are in the same block (no labels between them)
            span_end = p_matches[3].end()
            if '\n; <label>:' not in tail_txt[:span_end]:
                axis_setup = '\n'.join([
                    f'  %lp.wx = fmul fast float {nx}, {nx}',
                    f'  %lp.wy = fmul fast float {ny}, {ny}',
                    f'  %lp.wz = fmul fast float {nz}, {nz}',
                    f'  %lp.nx = fcmp fast olt float {nx}, 0.000000e+00',
                    f'  %lp.ny = fcmp fast olt float {ny}, 0.000000e+00',
                    f'  %lp.nz = fcmp fast olt float {nz}, 0.000000e+00',
                    '  %lp.ox = select i1 %lp.nx, i32 8, i32 0',
                    '  %lp.oy = select i1 %lp.ny, i32 24, i32 16',
                    '  %lp.oz = select i1 %lp.nz, i32 40, i32 32',
                ]) + '\n'
                rebuilt = []
                cur = 0
                prev_blk = f'%{eval_blk}'
                for k, pm in enumerate(p_matches):
                    rebuilt.append(tail_txt[cur:pm.start()])
                    lp_h, probe_idx, wk = pm.group(1), pm.group(2), pm.group(4)
                    if k == 0:
                        out_rgb = (pm.group(3), pm.group(5), pm.group(6))
                        in_rgb = ('0.000000e+00', '0.000000e+00', '0.000000e+00')
                    else:
                        out_rgb = (pm.group(7), pm.group(10), pm.group(13))
                        in_rgb = (pm.group(8) or pm.group(9), pm.group(11) or pm.group(12), pm.group(14) or pm.group(15))
                        if not all(out_rgb) or not all(in_rgb):
                            raise ValueError('LitProbe accumulate match failed for vertex %d' % k)
                    blk_lines = [
                        f'  %lp.on{k} = fcmp fast ogt float {wk}, 0.000000e+00',
                        f'  br i1 %lp.on{k}, label %lp.ld{k}, label %lp.jn{k}',
                        '',
                        f'lp.ld{k}:',
                        # X face
                        f'  %lp.lx{k} = call %dx.types.ResRet.i32 @dx.op.bufferLoad.i32(i32 68, %dx.types.Handle {lp_h}, i32 {probe_idx}, i32 %lp.ox)',
                        f'  %lp.lx{k}0 = extractvalue %dx.types.ResRet.i32 %lp.lx{k}, 0',
                        f'  %lp.lx{k}1 = extractvalue %dx.types.ResRet.i32 %lp.lx{k}, 1',
                        f'  %lp.xr{k} = call float @dx.op.legacyF16ToF32(i32 131, i32 %lp.lx{k}0)',
                        f'  %lp.xhi{k} = lshr i32 %lp.lx{k}0, 16',
                        f'  %lp.xg{k} = call float @dx.op.legacyF16ToF32(i32 131, i32 %lp.xhi{k})',
                        f'  %lp.xb{k} = call float @dx.op.legacyF16ToF32(i32 131, i32 %lp.lx{k}1)',
                        f'  %lp.axr{k} = fmul fast float %lp.xr{k}, %lp.wx',
                        f'  %lp.axg{k} = fmul fast float %lp.xg{k}, %lp.wx',
                        f'  %lp.axb{k} = fmul fast float %lp.xb{k}, %lp.wx',
                        # Y face
                        f'  %lp.ly{k} = call %dx.types.ResRet.i32 @dx.op.bufferLoad.i32(i32 68, %dx.types.Handle {lp_h}, i32 {probe_idx}, i32 %lp.oy)',
                        f'  %lp.ly{k}0 = extractvalue %dx.types.ResRet.i32 %lp.ly{k}, 0',
                        f'  %lp.ly{k}1 = extractvalue %dx.types.ResRet.i32 %lp.ly{k}, 1',
                        f'  %lp.yr{k} = call float @dx.op.legacyF16ToF32(i32 131, i32 %lp.ly{k}0)',
                        f'  %lp.yhi{k} = lshr i32 %lp.ly{k}0, 16',
                        f'  %lp.yg{k} = call float @dx.op.legacyF16ToF32(i32 131, i32 %lp.yhi{k})',
                        f'  %lp.yb{k} = call float @dx.op.legacyF16ToF32(i32 131, i32 %lp.ly{k}1)',
                        f'  %lp.syr{k} = call float @dx.op.tertiary.f32(i32 46, float %lp.yr{k}, float %lp.wy, float %lp.axr{k})',
                        f'  %lp.syg{k} = call float @dx.op.tertiary.f32(i32 46, float %lp.yg{k}, float %lp.wy, float %lp.axg{k})',
                        f'  %lp.syb{k} = call float @dx.op.tertiary.f32(i32 46, float %lp.yb{k}, float %lp.wy, float %lp.axb{k})',
                        # Z face
                        f'  %lp.lz{k} = call %dx.types.ResRet.i32 @dx.op.bufferLoad.i32(i32 68, %dx.types.Handle {lp_h}, i32 {probe_idx}, i32 %lp.oz)',
                        f'  %lp.lz{k}0 = extractvalue %dx.types.ResRet.i32 %lp.lz{k}, 0',
                        f'  %lp.lz{k}1 = extractvalue %dx.types.ResRet.i32 %lp.lz{k}, 1',
                        f'  %lp.zr{k} = call float @dx.op.legacyF16ToF32(i32 131, i32 %lp.lz{k}0)',
                        f'  %lp.zhi{k} = lshr i32 %lp.lz{k}0, 16',
                        f'  %lp.zg{k} = call float @dx.op.legacyF16ToF32(i32 131, i32 %lp.zhi{k})',
                        f'  %lp.zb{k} = call float @dx.op.legacyF16ToF32(i32 131, i32 %lp.lz{k}1)',
                        f'  %lp.szr{k} = call float @dx.op.tertiary.f32(i32 46, float %lp.zr{k}, float %lp.wz, float %lp.syr{k})',
                        f'  %lp.szg{k} = call float @dx.op.tertiary.f32(i32 46, float %lp.zg{k}, float %lp.wz, float %lp.syg{k})',
                        f'  %lp.szb{k} = call float @dx.op.tertiary.f32(i32 46, float %lp.zb{k}, float %lp.wz, float %lp.syb{k})',
                    ]
                    if k == 0:
                        blk_lines += [
                            f'  %lp.cr{k} = fmul fast float %lp.szr{k}, {wk}',
                            f'  %lp.cg{k} = fmul fast float %lp.szg{k}, {wk}',
                            f'  %lp.cb{k} = fmul fast float %lp.szb{k}, {wk}',
                        ]
                    else:
                        blk_lines += [
                            f'  %lp.cr{k} = call float @dx.op.tertiary.f32(i32 46, float %lp.szr{k}, float {wk}, float {in_rgb[0]})',
                            f'  %lp.cg{k} = call float @dx.op.tertiary.f32(i32 46, float %lp.szg{k}, float {wk}, float {in_rgb[1]})',
                            f'  %lp.cb{k} = call float @dx.op.tertiary.f32(i32 46, float %lp.szb{k}, float {wk}, float {in_rgb[2]})',
                        ]
                    blk_lines += [
                        f'  br label %lp.jn{k}',
                        '',
                        f'lp.jn{k}:',
                        f'  {out_rgb[0]} = phi float [ %lp.cr{k}, %lp.ld{k} ], [ {in_rgb[0]}, {prev_blk} ]',
                        f'  {out_rgb[1]} = phi float [ %lp.cg{k}, %lp.ld{k} ], [ {in_rgb[1]}, {prev_blk} ]',
                        f'  {out_rgb[2]} = phi float [ %lp.cb{k}, %lp.ld{k} ], [ {in_rgb[2]}, {prev_blk} ]',
                    ]
                    rebuilt.append('\n'.join(blk_lines) + '\n')
                    cur = pm.end()
                    prev_blk = f'%lp.jn{k}'
                rest = tail_txt[cur:]
                # Update downstream PHIs referencing %eval_blk -> %lp.jn3
                rest = re.sub(r', %' + re.escape(eval_blk) + r' \]', ', %lp.jn3 ]', rest)
                ir = ir[:m_nw.start()] + axis_setup + ''.join(rebuilt) + rest
                changed += 1

    if changed:
        ir = _renumber_unnamed(ir)
    return ir, changed


def _built_from(ir, value, leaf, depth=6):
    """`value` uses `leaf` within a few definitions."""
    frontier, seen = [value], set()
    for _ in range(depth):
        nxt = []
        for v in frontier:
            m = re.search(r'(?m)^  ' + re.escape(v) + r' = (.*)$', ir)
            if not m:
                continue
            ops = re.findall(r'%\d+', m.group(1))
            if leaf in ops:
                return True
            nxt += [o for o in ops if o not in seen]
            seen.update(ops)
        frontier = nxt
    return False


def cloud_raymarch_seam(ir):
    """Volumetric clouds raymarch (static cs 8a6c46c528ce5160, c944329b340f33c2): the two-halves eye split
    compares half-res pixel x > W_half (fcmp fast ogt) instead of >= (oge), so the right eye's leftmost column
    (x == W_half) falls into eye 1 at x_local = W_half (ndc_x > +1 with the left eye's matrix), painting a thin
    vertical sliver along the right eye's left edge. Rewrite ogt -> oge on that eye-select comparison."""
    m = re.search(
        r'(?m)^  (%\d+) = fcmp fast ogt float (%\d+), (%\d+)\n'
        r'  %\d+ = fsub fast float \2, \3\n'
        r'  %\d+ = fptoui float %\d+ to i32\n'
        r'  %\d+ = select i1 \1, i32 2, i32 1$',
        ir,
    )
    if not m:
        return ir, 0
    cmp_v, x_v, half_v = m.group(1), m.group(2), m.group(3)
    old = '  %s = fcmp fast ogt float %s, %s' % (cmp_v, x_v, half_v)
    new = '  %s = fcmp fast oge float %s, %s' % (cmp_v, x_v, half_v)
    ir, n = re.subn(r'(?m)^' + re.escape(old) + '$', new, ir, count=1)
    if n != 1:
        raise ValueError('cloud raymarch seam compare not rewritten')
    return ir, 1


EYE_RAY_ROWS = (93, 113)          # b12 SharedPixelConsts clip->ray (2.51, +4 from 2.5): 93-96 left, 113-116 right


def cloud_composite_eye(ir):
    """Volumetric clouds bilateral composite (static ps 9f75f848c9637a00, 2026-12-04):
    1. In two-halves stereo mode (b0[32].x != 0), the shader splits x into eye-local x < W/2 vs x >= W/2,
       but unconditionally loads b12 rows 109-112 (right eye only) for BOTH eyes -- omitting left eye 89-92.
       Under head roll, the ~28 deg horizontal offset of the right eye's off-axis frustum tilts the left eye's
       reconstructed ray.z by ~sin(roll)*tan(28 deg). Near the horizon, wrong ray.z crosses zero in mid-sky so
       |(cloud_min_z - cam.z) / ray.z| > scene_dist cuts a sharp dark band across the left eye's clouds
       (ManualSave-534) and wipes clouds in front of distant mountains in the left eye (ManualSave-533).
    2. In SBS mode the doubled eye-local x (x_local << 1) still adds +0.5 instead of +1.0 (0.25 px shift).
    3. The 2x2 bilateral textureGather on the half-res cloud buffers crosses the x == W/2 stereo seam.

    Fix: carry the shader's own `is_left = (x < W/2)` via phi into the SBS ray block, index b12 rows
    89-92 (left) vs 109-112 (right), use exact pixel center (+1.0), and clamp the gather UV within the
    pixel's own half-eye (0.75 cloud texel margin)."""
    if '%struct.VolumetricCludsState' not in ir:
        return ir, 0
    b0, b6, b12 = cbv_handle(ir, 0), cbv_handle(ir, 6), cbv_handle(ir, 12)
    if not b0 or not b6 or not b12:
        return ir, 0
    F = '%dx.types.CBufRet.f32'
    # Match only shaders that load right-eye ray rows without loading left-eye row.
    if re.search(r'cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(b12) + r', i32 ' + str(EYE_RAY_ROWS[0]) + r'\)', ir):
        return ir, 0
    r_loads = []
    for k in range(4):
        found = re.findall(
            r'(?m)^  (%\d+) = call ' + re.escape(F) + r' @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, '
            r'%dx\.types\.Handle ' + re.escape(b12) + r', i32 ' + str(EYE_RAY_ROWS[1] + k) + r'\)',
            ir,
        )
        if len(found) != 1:
            return ir, 0
        r_loads.append(found[0])

    # Locate the two-halves branch: br i1 %is_mono, label %merge, label %sbs_blk
    m_mode = re.search(
        r'(?m)^  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, '
        r'%dx\.types\.Handle ' + re.escape(b0) + r', i32 ' + str(HALVES_ROW) + r'\).*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \1, 0\n'
        r'  (%\d+) = icmp eq i32 \2, 0\n'
        r'  br i1 \3, label (%\d+), label (%\d+)$',
        ir,
    )
    if not m_mode:
        raise ValueError('cloud composite: SBS mode branch not found')
    is_mono, merge_lbl, sbs_lbl = m_mode.group(3), m_mode.group(4), m_mode.group(5)

    # Locate `is_left = fcmp fast ult float %x, %half_w` and its shifted x_local inside sbs_lbl
    m_split = re.search(
        r'(?m)^  (%\d+) = fcmp fast ult float (%\d+), (%\d+)\n'
        r'  %\d+ = fsub fast float \2, \3\n'
        r'  (%\d+) = fptoui float %\d+ to i32\n'
        r'  (%\d+) = select i1 \1, i32 %\d+, i32 \4\n'
        r'  (%\d+) = shl i32 \5, 1\n'
        r'  br label ' + re.escape(merge_lbl) + r'$',
        ir,
    )
    if not m_split:
        raise ValueError('cloud composite: left/right eye split not found')
    is_left_v, shifted_v = m_split.group(1), m_split.group(6)

    # Locate phi in merge_lbl that carries shifted_v from sbs_lbl and undef from entry (%0)
    m_phi = re.search(
        r'(?m)^  (%\d+) = phi i32 \[ ' + re.escape(shifted_v) + r', ' + re.escape(sbs_lbl) + r' \], \[ undef, (%\d+) \]$',
        ir,
    )
    if not m_phi:
        raise ValueError('cloud composite: shifted x phi not found')
    phi_x, entry_lbl = m_phi.group(1), m_phi.group(2)

    # Locate `uitofp phi_x` -> `fadd fast float %xf, 5.000000e-01`
    m_xfloat = re.search(r'(?m)^  (%\d+) = uitofp i32 ' + re.escape(phi_x) + r' to float$', ir)
    if not m_xfloat:
        raise ValueError('cloud composite: uitofp of shifted x not found')
    x_float_v = m_xfloat.group(1)

    # Locate cloud texture inverse width (`1.0 / b6[9].x`) and gather UV.x
    m_csize = re.search(
        r'(?m)^  (%\d+) = call ' + re.escape(F) + r' @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, '
        r'%dx\.types\.Handle ' + re.escape(b6) + r', i32 9\).*\n'
        r'  (%\d+) = extractvalue ' + re.escape(F) + r' \1, 0\n'
        r'  %\d+ = extractvalue ' + re.escape(F) + r' \1, 1\n'
        r'  (%\d+) = fdiv fast float 1\.000000e\+00, \2$',
        ir,
    )
    if not m_csize:
        raise ValueError('cloud composite: cloud texture size not found')
    inv_cloud_w = m_csize.group(3)

    gathers = re.findall(
        r'(?m)^  %\d+ = call %dx\.types\.ResRet\.f32 @dx\.op\.textureGather\.f32\(i32 73, '
        r'%dx\.types\.Handle %\d+, %dx\.types\.Handle %\d+, float (%\d+), float (%\d+),',
        ir,
    )
    if len(gathers) != 5 or len({u for u, _ in gathers}) != 1:
        raise ValueError('cloud composite: unexpected textureGather count (%d)' % len(gathers))
    gather_u = gathers[0][0]

    q = '%cce.'
    lines = ir.split('\n')

    # 1. Insert `%cce.left = phi i1` right after `%phi_x = phi i32` in merge_lbl
    at_phi = next(i for i, l in enumerate(lines) if l.startswith('  %s = phi i32 ' % phi_x))
    lines.insert(at_phi + 1, '  %sleft = phi i1 [ %s, %s ], [ true, %s ]' % (q, is_left_v, sbs_lbl, entry_lbl))

    # 2. Insert row selection right before the b12[109] load and rewrite rows 109..112
    at_r0 = next(i for i, l in enumerate(lines) if l.startswith('  %s = ' % r_loads[0]))
    row_code = [
        '  %sr0 = select i1 %sleft, i32 %d, i32 %d' % (q, q, EYE_RAY_ROWS[0], EYE_RAY_ROWS[1]),
        '  %sr1 = add i32 %sr0, 1' % (q, q),
        '  %sr2 = add i32 %sr0, 2' % (q, q),
        '  %sr3 = add i32 %sr0, 3' % (q, q),
    ]
    lines[at_r0:at_r0] = row_code
    for k, ld in enumerate(r_loads):
        at = next(i for i, l in enumerate(lines) if l.startswith('  %s = ' % ld))
        lines[at], n = re.subn(r'i32 %d\)' % (EYE_RAY_ROWS[1] + k), 'i32 %sr%d)' % (q, k), lines[at], count=1)
        if n != 1:
            raise ValueError('cloud composite: row %d not rewritten' % (EYE_RAY_ROWS[1] + k))

    # 3. Fix pixel-center offset for doubled eye-local x: +0.5 -> +1.0
    fixed_center = False
    for i, l in enumerate(lines):
        if re.match(r'^  %\d+ = fadd fast float ' + re.escape(x_float_v) + r', 5\.000000e-01$', l):
            lines[i] = l.replace('5.000000e-01', '1.000000e+00', 1)
            fixed_center = True
            break
    if not fixed_center:
        raise ValueError('cloud composite: eye-local pixel center add not found')

    # 4. Clamp bilateral textureGather UV.x to the pixel's own stereo half (0.75 cloud texel margin)
    first_gather = next(i for i, l in enumerate(lines) if '@dx.op.textureGather.f32(' in l)
    clamp_code = [
        '  %spad = fmul fast float %s, 7.500000e-01' % (q, inv_cloud_w),
        '  %slmax = fsub fast float 5.000000e-01, %spad' % (q, q),
        '  %srmin = fadd fast float 5.000000e-01, %spad' % (q, q),
        '  %sul = call float @dx.op.binary.f32(i32 36, float %s, float %slmax)' % (q, gather_u, q),
        '  %sur = call float @dx.op.binary.f32(i32 35, float %s, float %srmin)' % (q, gather_u, q),
        '  %susbs = select i1 %sleft, float %sul, float %sur' % (q, q, q, q),
        '  %su = select i1 %s, float %s, float %susbs' % (q, is_mono, gather_u, q),
    ]
    lines[first_gather:first_gather] = clamp_code
    rewritten_gathers = 0
    for i in range(first_gather + len(clamp_code), len(lines)):
        if '@dx.op.textureGather.f32(' in lines[i]:
            old_tok = ', float %s, ' % gather_u
            if old_tok in lines[i]:
                lines[i] = lines[i].replace(old_tok, ', float %su, ' % q, 1)
                rewritten_gathers += 1
    if rewritten_gathers != 5:
        raise ValueError('cloud composite: expected 5 textureGathers rewritten, got %d' % rewritten_gathers)

    return '\n'.join(lines), 1


def cloud_tile_classifier_eye(ir):
    """Volumetric clouds tile classifier (static cs 6c70d8fa88d7fd5a, f2a34ef4eb5ac98f, 2026-12-04):
    Classifies each 16x16 (or 32x32) screen tile into the indirect dispatch & composite draw list by testing
    `cam.z + tile_max_depth * ray_z >= cloud_min_z`. In two-halves stereo mode (b0[32].x != 0):
    1. It evaluates ray_z with the UNION frame matrix b12[21..24].z and full-SBS ndc_x ([-1, 0] left, [0, +1]
       right). At roll == 0, right.z == 0 hides the error; at roll != 0, right.z = -sin(roll)*tan_fov shifts
       ray_z steeply negative for one eye, falsely culling cloud tiles over distant mountains (ManualSave-533).
    2. It samples one unrolled offset (tile_x + tile/2, tile_y - tile), assuming screen -Y is world +Z.

    Fix: in SBS mode, compute eye-local tile center NDC, select each eye's own ray matrix b12[89..92] (left)
    or b12[109..112] (right), normalize ray_z per unit planar depth via scale-invariant `p.z / dot(p, fwd)`
    (using b12[1..3].z forward), and add the exact roll-safe conservative tile bound
    `(|row0.z| * dx_ndc + |row1.z| * dy_ndc) / |dot(p, fwd)|` with 1.5-tile padding in both X and Y."""
    if '%struct.VolumetricCludsState' not in ir or '@dx.op.atomicBinOp.i32' not in ir:
        return ir, 0
    b0, b1, b6, b12 = cbv_handle(ir, 0), cbv_handle(ir, 1), cbv_handle(ir, 6), cbv_handle(ir, 12)
    if not b0 or not b1 or not b6 or not b12:
        return ir, 0
    F = '%dx.types.CBufRet.f32'

    # Match the mono union ray_z sequence: b12[21..24].z combined by FMad, then multiplied by max_depth
    m_ray = re.search(
        r'(?m)^  (%\d+) = call ' + re.escape(F) + r' @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(b12) + r', i32 21\).*\n'
        r'  (%\d+) = extractvalue ' + re.escape(F) + r' \1, 2\n'
        r'  (%\d+) = call ' + re.escape(F) + r' @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(b12) + r', i32 22\).*\n'
        r'  (%\d+) = extractvalue ' + re.escape(F) + r' \3, 2\n'
        r'  (%\d+) = call ' + re.escape(F) + r' @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(b12) + r', i32 23\).*\n'
        r'  (%\d+) = extractvalue ' + re.escape(F) + r' \5, 2\n'
        r'  (%\d+) = call ' + re.escape(F) + r' @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(b12) + r', i32 24\).*\n'
        r'  (%\d+) = extractvalue ' + re.escape(F) + r' \7, 2\n'
        r'  (%\d+) = fmul fast float \2, %\d+\n'
        r'  (%\d+) = call float @dx\.op\.tertiary\.f32\(i32 46, float \4, float %\d+, float \9\).*\n'
        r'  (%\d+) = call float @dx\.op\.tertiary\.f32\(i32 46, float \6, float 1\.000000e\+00, float \10\).*\n'
        r'  (%\d+) = call float @dx\.op\.tertiary\.f32\(i32 46, float \8, float 1\.000000e\+00, float \11\).*$',
        ir,
    )
    if not m_ray:
        return ir, 0
    mono_rz = m_ray.group(12)

    # Find `%mul = fmul fast float %max_depth, %mono_rz`
    m_mul = re.search(r'(?m)^  (%\d+) = fmul fast float (%\d+), ' + re.escape(mono_rz) + r'$', ir)
    if not m_mul:
        raise ValueError('cloud tile classifier: depth * ray_z multiply not found')
    mul_v = m_mul.group(1)

    # Locate tile_size (`mul i32 8|16, %scale`), full-res tile_x (`mul i32 %phi_half_x, %scale`),
    # full-res tile_y (`mul i32 %tile_row, %tile_size`), and `is_sbs` (`b0[32].x != 0`) dominating label %185.
    m_ts = re.search(
        r'(?m)^  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' + re.escape(b6) + r', i32 8\).*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \1, 3\n'
        r'  (%\d+) = mul i32 (?:8|16), \2$',
        ir,
    )
    if not m_ts:
        raise ValueError('cloud tile classifier: tile_size not found')
    tile_size_v = m_ts.group(3)

    m_txy = re.search(
        r'(?m)^  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' + re.escape(b6) + r', i32 8\).*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \1, 3\n'
        r'  (%\d+) = mul i32 %\d+, \2\n'
        r'(?:  %\d+ = load i32.*\n)*'
        r'  (%\d+) = mul i32 %\d+, ' + re.escape(tile_size_v) + r'\n'
        r'(?:  %\d+ = load i32.*\n)*'
        r'  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' + re.escape(b0) + r', i32 ' + str(HALVES_ROW) + r'\).*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \5, 0\n'
        r'  (%\d+) = icmp ne i32 \6, 0$',
        ir,
    )
    if not m_txy:
        raise ValueError('cloud tile classifier: tile_x / tile_y / is_sbs not found')
    tile_x_v, tile_y_v, is_sbs_v = m_txy.group(3), m_txy.group(4), m_txy.group(7)

    # Locate inv_H = b12[27].w
    m_inv = re.search(
        r'(?m)^  (%\d+) = call ' + re.escape(F) + r' @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(b12) + r', i32 27\).*\n'
        r'  %\d+ = extractvalue ' + re.escape(F) + r' \1, 2\n'
        r'  (%\d+) = extractvalue ' + re.escape(F) + r' \1, 3$',
        ir,
    )
    if not m_inv:
        raise ValueError('cloud tile classifier: b12[27].w inv_H not found')
    inv_h_v = m_inv.group(2)

    q = '%ctc.'
    eps_lit = ham.lit(1e-6)
    code = [
        '  %sdims = call %s @dx.op.cbufferLoadLegacy.f32(i32 59, %%dx.types.Handle %s, i32 9)' % (q, F, b6),
        '  %sfw = extractvalue %s %sdims, 2' % (q, F, q),
        '  %shw = fmul fast float %sfw, 5.000000e-01' % (q, q),
        '  %stx = uitofp i32 %s to float' % (q, tile_x_v),
        '  %sty = uitofp i32 %s to float' % (q, tile_y_v),
        '  %sts = uitofp i32 %s to float' % (q, tile_size_v),
        '  %sright = fcmp fast oge float %stx, %shw' % (q, q, q),
        '  %stx_r = fsub fast float %stx, %shw' % (q, q, q),
        '  %slx = select i1 %sright, float %stx_r, float %stx' % (q, q, q, q),
        '  %shts = fmul fast float %sts, 5.000000e-01' % (q, q),
        '  %scx0 = fadd fast float %slx, %shts' % (q, q, q),
        '  %scx = fadd fast float %scx0, 5.000000e-01' % (q, q),
        '  %scy0 = fadd fast float %sty, %shts' % (q, q, q),
        '  %scy = fadd fast float %scy0, 5.000000e-01' % (q, q),
        '  %sux = fdiv fast float %scx, %shw' % (q, q, q),
        '  %sux2 = fmul fast float %sux, 2.000000e+00' % (q, q),
        '  %sndcx = fadd fast float %sux2, -1.000000e+00' % (q, q),
        '  %suy = fmul fast float %scy, %s' % (q, q, inv_h_v),
        '  %suy2 = fmul fast float %suy, 2.000000e+00' % (q, q),
        '  %sndcny = fsub fast float 1.000000e+00, %suy2' % (q, q),
        '  %spad = fmul fast float %sts, 1.500000e+00' % (q, q),
        '  %sdx0 = fdiv fast float %spad, %shw' % (q, q, q),
        '  %sdx = fmul fast float %sdx0, 2.000000e+00' % (q, q),
        '  %sdy0 = fmul fast float %spad, %s' % (q, q, inv_h_v),
        '  %sdy = fmul fast float %sdy0, 2.000000e+00' % (q, q),
        '  %srow0 = select i1 %sright, i32 %d, i32 %d' % (q, q, EYE_RAY_ROWS[1], EYE_RAY_ROWS[0]),
        '  %srow1 = add i32 %srow0, 1' % (q, q),
        '  %srow2 = add i32 %srow0, 2' % (q, q),
        '  %srow3 = add i32 %srow0, 3' % (q, q),
    ]
    for k in range(4):
        code.append('  %sm%d = call %s @dx.op.cbufferLoadLegacy.f32(i32 59, %%dx.types.Handle %s, i32 %srow%d)' % (q, k, F, b12, q, k))
        for c, axis in enumerate('xyz'):
            code.append('  %sm%d%s = extractvalue %s %sm%d, %d' % (q, k, axis, F, q, k, c))
    for axis in 'xyz':
        code += [
            '  %sp0%s = fmul fast float %sm0%s, %sndcx' % (q, axis, q, axis, q),
            '  %sp1%s = call float @dx.op.tertiary.f32(i32 46, float %sm1%s, float %sndcny, float %sp0%s)' % (q, axis, q, axis, q, q, axis),
            '  %sp2%s = fadd fast float %sm2%s, %sm3%s' % (q, axis, q, axis, q, axis),
            '  %sp%s = fadd fast float %sp1%s, %sp2%s' % (q, axis, q, axis, q, axis),
        ]
    # Frame forward = (b12[1].z, b12[2].z, b12[3].z)
    for k, axis in enumerate('xyz', start=1):
        code += [
            '  %sf%d = call %s @dx.op.cbufferLoadLegacy.f32(i32 59, %%dx.types.Handle %s, i32 %d)' % (q, k, F, b12, k),
            '  %sf%s = extractvalue %s %sf%d, 2' % (q, axis, F, q, k),
        ]
    code += [
        '  %sd0 = fmul fast float %spx, %sfx' % (q, q, q),
        '  %sd1 = call float @dx.op.tertiary.f32(i32 46, float %spy, float %sfy, float %sd0)' % (q, q, q, q),
        '  %sden = call float @dx.op.tertiary.f32(i32 46, float %spz, float %sfz, float %sd1)' % (q, q, q, q),
        '  %snden = fsub fast float 0.000000e+00, %sden' % (q, q),
        '  %saden0 = call float @dx.op.binary.f32(i32 35, float %sden, float %snden)' % (q, q, q),
        '  %saden = call float @dx.op.binary.f32(i32 35, float %saden0, float %s)' % (q, q, eps_lit),
        '  %sdneg = fcmp fast olt float %sden, 0.000000e+00' % (q, q),
        '  %snsafe = fsub fast float 0.000000e+00, %saden' % (q, q),
        '  %ssden = select i1 %sdneg, float %snsafe, float %saden' % (q, q, q, q),
        '  %snr0z = fsub fast float 0.000000e+00, %sm0z' % (q, q),
        '  %sar0z = call float @dx.op.binary.f32(i32 35, float %sm0z, float %snr0z)' % (q, q, q),
        '  %snr1z = fsub fast float 0.000000e+00, %sm1z' % (q, q),
        '  %sar1z = call float @dx.op.binary.f32(i32 35, float %sm1z, float %snr1z)' % (q, q, q),
        '  %spz0 = fmul fast float %sar0z, %sdx' % (q, q, q),
        '  %spz1 = call float @dx.op.tertiary.f32(i32 46, float %sar1z, float %sdy, float %spz0)' % (q, q, q, q),
        '  %srzc = fdiv fast float %spz, %ssden' % (q, q, q),
        '  %srzp = fdiv fast float %spz1, %saden' % (q, q, q),
        '  %srzm = fadd fast float %srzc, %srzp' % (q, q, q),
        '  %srz = select i1 %s, float %srzm, float %s' % (q, is_sbs_v, q, mono_rz),
    ]

    lines = ir.split('\n')
    at_mul = next(i for i, l in enumerate(lines) if l.startswith('  %s = ' % mul_v))
    lines[at_mul] = re.sub(re.escape(mono_rz) + r'\b', q + 'rz', lines[at_mul], count=1)
    lines[at_mul:at_mul] = code
    return '\n'.join(lines), 1


def vision_decal_output_half(ir):
    """2.5 engine stereo VisionMode output-res deferred decal split fix (Bug #2, 2026-12-05).

    VisionMode / drone scanner road-highlight decals (e.g. e84ab15e358200b3 and 33 sibling permutations)
    render at output resolution (b1[47].x = full output width, e.g. 5296) rather than render resolution
    (b0[2].x = render width, e.g. 3072). In the two-halves stereo branch (b0[32].x != 0), the engine
    incorrectly computes the eye split half-width as `uint(b0[2].x * 0.5)` instead of `uint(b1[47].x * 0.5)`.
    Every right-eye pixel then subtracts 1536 instead of 2648, shifting its OBB test +1112 px off-target
    so the highlight vanishes in the right eye. Rewrite that single `b0[2]` load to `b1[47]`."""
    b0, b1, b12 = cbv_handle(ir, 0), cbv_handle(ir, 1), cbv_handle(ir, 12)
    if not b0 or not b1 or not b12:
        return ir, 0
    # Require both b12[139] (2.51, +4 from 2.5's 135: output->render scale used by VisionMode decals) and b1[47] (output resolution)
    if not re.search(r'cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(b12) + r', i32 139\)', ir):
        return ir, 0
    if not re.search(r'cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(b1) + r', i32 47\)', ir):
        return ir, 0
    if not re.search(r'cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' + re.escape(b0) + r', i32 ' + str(HALVES_ROW) + r'\)', ir):
        return ir, 0
    pat = re.compile(
        r'(?m)^  (%\d+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, '
        r'%dx\.types\.Handle ' + re.escape(b0) + r', i32 2\)([^\n]*)\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 \1, 0\n'
        r'  (%\d+) = fmul fast float \3, 5\.000000e-01\n'
        r'  (%\d+) = fptoui float \4 to i32\n'
        r'  (%\d+) = icmp ult i32 %\d+, \5$'
    )
    matches = list(pat.finditer(ir))
    if not matches:
        return ir, 0
    if len(matches) != 1:
        raise ValueError('vision_decal_output_half: expected 1 split match, found %d' % len(matches))
    m = matches[0]
    old_load = '  %s = call %%dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %%dx.types.Handle %s, i32 2)%s' % (
        m.group(1), b0, m.group(2))
    new_load = '  %s = call %%dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %%dx.types.Handle %s, i32 47)%s' % (
        m.group(1), b1, m.group(2))
    patched_block = m.group(0).replace(old_load, new_load, 1)
    return ir[:m.start()] + patched_block + ir[m.end():], 1


def foliage_ign_stabilize(ir):
    """SpeedTree foliage IGN alpha-cutout & shadow-map LOD stabilization (Bug #3B, 2026-12-05).

    SpeedTree foliage pixel shaders (both depth-only shadow-map PS and GBuffer PS) apply screen-space
    Interleaved Gradient Noise (IGN) with a frame-animated offset to the alpha-test threshold:
        threshold = min((1.0 + IGN(SV_Pos.xy + frame_off)) * base_thresh, 0.9)
    In VR stereo and across frames, different screen-space pixel coordinates and frame offsets discard
    different foliage texels between left/right eyes and between frames, causing severe shimmering and
    shadow-map flicker on bushes/trees.
    Fix:
    1. Replace the IGN `[0, 1)` term feeding `fadd fast float %ign, 1.000000e+00` -> `5.000000e-01`
       (constant `1.5 * base_thresh`), ONLY when followed by the SpeedTree `fmin(..., 0.9)` + `discard`.
    2. On depth-only shadow-map foliage PS (no `storeOutput`), also freeze the temporal LOD cross-fade
       3D blue-noise slice (`b0[30].y & 63` -> `0`) so shadow-map foliage LOD dither stops flickering."""
    ign_pat1 = re.compile(
        r'(?m)(^  (%\d+) = call float @dx\.op\.dot2\.f32\(i32 54, float %\d+, float %\d+, '
        r'float 0x3FB12E2860000000, float 0x3F77E8B200000000\)[^\n]*\n'
        r'  (%\d+) = call float @dx\.op\.unary\.f32\(i32 22, float \2\)[^\n]*\n'
        r'  (%\d+) = fmul fast float \3, 0x404A7DD040000000\n'
        r'  (%\d+) = call float @dx\.op\.unary\.f32\(i32 22, float \4\)[^\n]*\n)'
        r'  (%\d+) = fadd fast float \5, 1\.000000e\+00\n'
        r'(  (%\d+) = fmul fast float \6, %\d+\n'
        r'  %\d+ = call float @dx\.op\.binary\.f32\(i32 36, float \8, float 0x3FECCCCCC0000000\)[^\n]*\n)'
    )
    ign_pat2 = re.compile(
        r'(?m)(^  (%\d+) = call float @dx\.op\.dot2\.f32\(i32 54, float %\d+, float %\d+, '
        r'float 0x3FB12E2860000000, float 0x3F77E8B200000000\)[^\n]*\n'
        r'  (%\d+) = call float @dx\.op\.unary\.f32\(i32 22, float \2\)[^\n]*\n'
        r'  (%\d+) = fmul fast float \3, 0x404A7DD040000000\n'
        r'  (%\d+) = call float @dx\.op\.unary\.f32\(i32 22, float \4\)[^\n]*\n)'
        r'  (%\d+) = fsub fast float (%\d+), \5\n'
        r'(  (%\d+) = fcmp fast olt float \6, 0\.000000e\+00\n'
        r'  call void @dx\.op\.discard\(i32 82, i1 \9\))'
    )
    m1 = list(ign_pat1.finditer(ir))
    m2 = list(ign_pat2.finditer(ir))
    if not m1 and not m2:
        return ir, 0
    if len(m1) + len(m2) != 1:
        raise ValueError('foliage_ign_stabilize: expected 1 IGN cutout match, found %d+%d' % (len(m1), len(m2)))
    if m1:
        m = m1[0]
        tail = ir[m.end():m.end() + 900]
        if '@dx.op.discard(' not in tail:
            return ir, 0
        add_v = m.group(6)
        ir = (
            ir[:m.start()]
            + m.group(1)
            + f'  {add_v} = fadd fast float 5.000000e-01, 1.000000e+00\n'
            + m.group(7)
            + ir[m.end():]
        )
    else:
        m = m2[0]
        sub_v, alpha_v = m.group(6), m.group(7)
        ir = (
            ir[:m.start()]
            + m.group(1)
            + f'  {sub_v} = fsub fast float {alpha_v}, 5.000000e-01\n'
            + m.group(8)
            + ir[m.end():]
        )
    sites = 1
    # Depth-only shadow-map foliage PS: freeze temporal LOD blue-noise slice (b0[30].y & 63 -> 0)
    if '@dx.op.storeOutput.' not in ir:
        b0 = cbv_handle(ir, 0)
        if b0:
            lod_pat = re.compile(
                r'(?m)(^  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, '
                r'%dx\.types\.Handle ' + re.escape(b0) + r', i32 30\)[^\n]*\n'
                r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \2, 1\n'
                r'  (%\d+) = and i32 \3, 63\n)'
                r'(  %\d+ = call %dx\.types\.ResRet\.f32 @dx\.op\.textureLoad\.f32\(i32 66, '
                r'%dx\.types\.Handle %\d+, i32 0, i32 %\d+, i32 %\d+, )i32 \4(, )'
            )
            lm = lod_pat.search(ir)
            if lm:
                ir = ir[:lm.start()] + lm.group(1) + lm.group(5) + 'i32 0' + lm.group(6) + ir[lm.end():]
                sites += 1
    return ir, sites


def screen_glitch_eye(ir):
    """2.51 screen_glitch.mt PS regression (4ba6126bde2546a0, ed656e0d9efad83b):
    In 2.51 CDPR dropped the right-eye `+ width` offset (`cb1[53].y == 2`) before `* 0.5` on
    BOTH `t51` stencil TextureLoads AND the `t32` scene-color SampleLevel, leaving ONLY `* 0.5`.
    As a result, the Left Eye sampled `[0..0.5]` (normal), while the Right Eye ALSO sampled the
    Left Eye's `[0..0.5]` half during Relic malfunction / cough and death!
    Fix:
    1. Carry a `%sg.right` phi from the shader's existing `SV_Position.x >= half_width` split
       (works identically in both per-eye and single-pass full-SBS draws, with DRS on or off).
    2. Use `%sg.right` for `t33` depth (`cb1[53].y == 2` -> `%sg.right`), restore the 2.50 right-eye
       `+ cb0[3].x` before `* 0.5` on both `t51` stencil reads, and restore the 2.50 right-eye
       `+ active_width` before `* 0.5` (with eye-half clamp to prevent cross-seam bleed) on `t32`."""
    if '!"ps"' not in ir:
        return ir, 0
    b0, b1 = cbv_handle(ir, 0), cbv_handle(ir, 1)
    if not b0 or not b1:
        return ir, 0
    # Match the top SV_Position.x half-split block unique to screen-space VFX PS:
    top_pat = re.compile(
        r'(?m)^  (%\d+) = call float @dx\.op\.loadInput\.f32\(i32 4, i32 0, i32 0, i8 0, i32 undef\)[^\n]*\n'
        r'  %\d+ = call float @dx\.op\.loadInput\.f32\(i32 4, i32 0, i32 0, i8 1, i32 undef\)[^\n]*\n'
        r'  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' + re.escape(b0) + r', i32 32\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \2, 0\n'
        r'  (%\d+) = icmp eq i32 \3, 0\n'
        r'  br i1 \4, label (%(\d+)), label (%\d+)\n\n'
        r'; <label>:\d+[^\n]*\n'
        r'  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' + re.escape(b0) + r', i32 11\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \8, 3\n'
        r'  (%\d+) = icmp eq i32 \9, 0\n'
        r'  br i1 \10, label (%(\d+)), label (%(\d+))\n\n'
        r'; <label>:\12[^\n]*\n'
        r'  (%\d+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(b0) + r', i32 3\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 \15, 0\n'
        r'  (%\d+) = fmul fast float \16, 5\.000000e-01\n'
        r'  (%\d+) = fcmp fast oge float \1, \17\n'
        r'  (%\d+) = fsub fast float \1, \17\n'
        r'  (%\d+) = select i1 \18, float \19, float \1\n'
        r'  (%\d+) = fmul fast float \20, 2\.000000e\+00\n'
        r'  br label \5\n\n'
        r'; <label>:\14[^\n]*\n'
        r'  (%\d+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(b1) + r', i32 47\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 \22, 0\n'
        r'  (%\d+) = fcmp fast oge float \1, \23\n'
        r'  (%\d+) = fsub fast float \1, \23\n'
        r'  (%\d+) = select i1 \24, float \25, float \1\n'
        r'  (%\d+) = fmul fast float \26, 2\.000000e\+00\n'
        r'  br label \5\n\n'
        r'; <label>:\6[^\n]*\n'
        r'(  %\d+ = phi float \[ \27, \13 \], \[ \21, \11 \], \[ \1, %0 \])'
    )
    tm = top_pat.search(ir)
    if not tm:
        return ir, 0

    # Match the broken 2.51 t32 SampleLevel block (multiplies x by 0.5 without right-eye offset):
    color_pat = re.compile(
        r'(?m)(^  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' + re.escape(b0) + r', i32 11\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \2, 3\n'
        r'  (%\d+) = icmp ne i32 \3, 0\n'
        r'  (%\d+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(b0) + r', i32 4\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 \5, 2\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 \5, 3\n'
        r'  (%\d+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(b0) + r', i32 2\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 \8, 2\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 \8, 3\n'
        r'  (%\d+) = select i1 \4, float \6, float \9\n'
        r'  (%\d+) = select i1 \4, float \7, float \10\n'
        r'  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' + re.escape(b0) + r', i32 32\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \13, 0\n'
        r'  (%\d+) = icmp ne i32 \14, 0\n)'
        r'  (%\d+) = fmul fast float (%\d+), 5\.000000e-01\n'
        r'(  (%\d+) = select i1 \15, float \16, float \17\n'
        r'  (%\d+) = fmul fast float \19, \11\n'
        r'  (%\d+) = fmul fast float \12, %\d+\n'
        r'  %\d+ = call %dx\.types\.ResRet\.f32 @dx\.op\.sampleLevel\.f32\(i32 62,)'
    )
    cm = color_pat.search(ir)
    if not cm:
        return ir, 0

    # Match the broken 2.51 t51 stencil block (both TextureLoads multiply x by 0.5 without right-eye offset):
    stencil_pat = re.compile(
        r'(?m)(^  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' + re.escape(b0) + r', i32 32\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \2, 0\n'
        r'  (%\d+) = icmp ne i32 \3, 0\n)'
        r'  (%\d+) = fmul fast float (%\d+), 5\.000000e-01\n'
        r'(  (%\d+) = select i1 \4, float \5, float \6\n'
        r'  (%\d+) = fptosi float \8 to i32\n'
        r'  (%\d+) = fptosi float %\d+ to i32\n'
        r'  (%\d+) = call %dx\.types\.ResRet\.i32 @dx\.op\.textureLoad\.i32\(i32 66,[^\n]+\n'
        r'  (%\d+) = extractvalue %dx\.types\.ResRet\.i32 \11, 1\n'
        r'  (%\d+) = and i32 \12, 31\n'
        r'  (%\d+) = icmp eq i32 \13, 13\n'
        r'  (%\d+) = uitofp i1 \14 to float\n'
        r'  (%\d+) = fmul fast float %\d+, %\d+\n'
        r'  (%\d+) = fmul fast float %\d+, %\d+\n)'
        r'  (%\d+) = fmul fast float \16, 5\.000000e-01\n'
        r'(  (%\d+) = select i1 \4, float \18, float \16\n)'
    )
    sm = stencil_pat.search(ir)
    if not sm:
        raise ValueError('screen_glitch_eye: found broken t32 color read without matching t51 stencil block')

    # 1. Add `%sg.right` phi right after top SV_Position.x phi.
    drs_blk, nodrs_blk = tm.group(13), tm.group(11)
    cmp_drs, cmp_nodrs = tm.group(24), tm.group(18)
    phi_line = tm.group(28)
    new_phi = phi_line + f'\n  %sg.right = phi i1 [ {cmp_drs}, {drs_blk} ], [ {cmp_nodrs}, {nodrs_blk} ], [ false, %0 ]'
    ir = ir[:tm.start(28)] + new_phi + ir[tm.end(28):]

    # 2. Rewrite `t33` depth `cb1[53].y == 2` to use `%sg.right` too (works for both per-eye and full-SBS).
    # Keep the numeric SSA slots sequential for LLVM 3.7's unnamed value numbering.
    depth_pat = re.compile(
        r'(?m)(^  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' + re.escape(b1) + r', i32 ' + str(KIND_ROW) + r'\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \2, ' + str(KIND_LANE) + r'\n'
        r'  (%\d+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(b0) + r', i32 3\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 \4, 0\n)'
        r'  (%\d+) = icmp eq i32 \3, 2\n'
        r'(  (%\d+) = fadd fast float \5, (%\d+)\n'
        r'  (%\d+) = select i1 \6, float \8, float \9\n)'
    )
    sites = 0
    dm = depth_pat.search(ir)
    if dm:
        rep_d = (
            dm.group(1)
            + f'  {dm.group(6)} = and i1 %sg.right, true\n'
            + dm.group(7)
        )
        ir = ir[:dm.start()] + rep_d + ir[dm.end():]
        sites += 1

    # 3. Restore right-eye `+ cb0[3].x` before `* 0.5` on BOTH `t51` stencil TextureLoads.
    sm = stencil_pat.search(ir)
    if not sm:
        raise ValueError('screen_glitch_eye: stencil block vanished')
    s1_mul, s1_x, s2_x, s2_mul = sm.group(5), sm.group(6), sm.group(16), sm.group(18)
    s1_fix = (
        f'  %sg.sw.ld = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {b0}, i32 3)\n'
        f'  %sg.sw = extractvalue %dx.types.CBufRet.f32 %sg.sw.ld, 0\n'
        f'  %sg.s1.lo = fcmp fast olt float {s1_x}, 0.000000e+00\n'
        f'  %sg.s1.c0 = select i1 %sg.s1.lo, float 0.000000e+00, float {s1_x}\n'
        f'  %sg.s1.hi = fcmp fast ogt float %sg.s1.c0, %sg.sw\n'
        f'  %sg.s1.c = select i1 %sg.s1.hi, float %sg.sw, float %sg.s1.c0\n'
        f'  %sg.s1.add = fadd fast float %sg.sw, %sg.s1.c\n'
        f'  %sg.s1.sel = select i1 %sg.right, float %sg.s1.add, float %sg.s1.c\n'
        f'  {s1_mul} = fmul fast float %sg.s1.sel, 5.000000e-01\n'
    )
    s2_fix = (
        f'  %sg.s2.lo = fcmp fast olt float {s2_x}, 0.000000e+00\n'
        f'  %sg.s2.c0 = select i1 %sg.s2.lo, float 0.000000e+00, float {s2_x}\n'
        f'  %sg.s2.hi = fcmp fast ogt float %sg.s2.c0, %sg.sw\n'
        f'  %sg.s2.c = select i1 %sg.s2.hi, float %sg.sw, float %sg.s2.c0\n'
        f'  %sg.s2.add = fadd fast float %sg.sw, %sg.s2.c\n'
        f'  %sg.s2.sel = select i1 %sg.right, float %sg.s2.add, float %sg.s2.c\n'
        f'  {s2_mul} = fmul fast float %sg.s2.sel, 5.000000e-01\n'
    )
    ir = ir[:sm.start()] + sm.group(1) + s1_fix + sm.group(7) + s2_fix + sm.group(19) + ir[sm.end():]
    sites += 2

    # 4. Restore 2.50 right-eye `+ active_width` before `* 0.5` (with eye-half clamp) on `t32` SampleLevel.
    cm = color_pat.search(ir)
    if not cm:
        raise ValueError('screen_glitch_eye: color block vanished')
    drs_cond, inv_drs_w, cb0_row2 = cm.group(4), cm.group(6), cm.group(8)
    c_mul, c_x = cm.group(16), cm.group(17)
    c_fix = (
        f'  %sg.dw = fdiv fast float 1.000000e+00, {inv_drs_w}\n'
        f'  %sg.nw = extractvalue %dx.types.CBufRet.f32 {cb0_row2}, 0\n'
        f'  %sg.aw = select i1 {drs_cond}, float %sg.dw, float %sg.nw\n'
        f'  %sg.c.lo = fcmp fast olt float {c_x}, 0.000000e+00\n'
        f'  %sg.c.c0 = select i1 %sg.c.lo, float 0.000000e+00, float {c_x}\n'
        f'  %sg.c.hi = fcmp fast ogt float %sg.c.c0, %sg.aw\n'
        f'  %sg.c.c = select i1 %sg.c.hi, float %sg.aw, float %sg.c.c0\n'
        f'  %sg.c.add = fadd fast float %sg.aw, %sg.c.c\n'
        f'  %sg.c.sel = select i1 %sg.right, float %sg.c.add, float %sg.c.c\n'
        f'  {c_mul} = fmul fast float %sg.c.sel, 5.000000e-01\n'
    )
    ir = ir[:cm.start()] + cm.group(1) + c_fix + cm.group(18) + ir[cm.end():]
    sites += 1
    return ir, sites


def hud_glitch_compose_eye(ir):
    """CompositionShaderParams HUD composite CS stereo glitch bug (m_hud_occupiedTiles 81cc739b21af9b5a,
    m_hud_vignetteTexture 86e5639e7357917c, m_hud_disabledTiles e69dc0ce1336b590):
    In a single full-SBS compute dispatch over both eyes, when cb6[0].y > 0 (Relic malfunction / cough /
    death glitch swirl), the shader has three compounding bugs:
    1. Pre-halves per-eye U (`u_eye * 0.5`) BEFORE the radial swirl around `(0.5, 0.5)`, shifting the
       swirl center off-eye.
    2. After the swirl, multiplies V by `2.0` (`v * 2.0`), zooming/stretching vertically by 2x and
       reading out-of-bounds black on the bottom half of the screen.
    3. Checks `cb1[53].y == 2` (camera eye in a full-SBS CS!) instead of the pixel's own half
       `u_raw >= 0.5`, and never scales swirled U into `[0, 0.5)`.
    Fix: keep `u_eye` unscaled `[0, 1)` into the swirl, then map swirled `(u, v) in [0, 1)^2` back to
    the pixel's own SBS half: `u_sbs = u * 0.5 + (u_raw >= 0.5 ? 0.5 : 0.0)`, `v_sbs = v`."""
    if '!"cs"' not in ir:
        return ir, 0
    b1 = cbv_handle(ir, 1)
    if not b1:
        return ir, 0
    # 1. Pre-swirl block:
    #    %206 = fcmp fast oge float %37, 5.000000e-01
    #    %207 = select i1 %206, float %56, float %37
    #    %208 = fmul fast float %202, 5.000000e-01
    pre_pat = re.compile(
        r'(?m)(^  (%\d+) = fcmp fast oge float (%\d+), 5\.000000e-01\n'
        r'  (%\d+) = select i1 \2, float %\d+, float \3\n)'
        r'  (%\d+) = fmul fast float (%\d+), 5\.000000e-01\n'
        r'(  br label %\d+\n)'
    )
    # 2. Post-swirl SBS remap block:
    #    %734 = fmul fast float %732, 2.000000e+00
    #    %735 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle <b1>, i32 53)
    #    %736 = extractvalue %dx.types.CBufRet.i32 %735, 1
    #    %737 = icmp eq i32 %736, 2
    #    %738 = fadd fast float %731, 5.000000e-01
    #    %739 = select i1 %737, float %738, float %731
    post_pat = re.compile(
        r'(?m)^  (%\d+) = fmul fast float (%\d+), 2\.000000e\+00\n'
        r'  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' + re.escape(b1) + r', i32 ' + str(KIND_ROW) + r'\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \3, ' + str(KIND_LANE) + r'\n'
        r'  (%\d+) = icmp eq i32 \4, 2\n'
        r'  (%\d+) = fadd fast float (%\d+), 5\.000000e-01\n'
        r'  (%\d+) = select i1 \5, float \6, float \7\n'
    )
    pm = post_pat.search(ir)
    if not pm:
        return ir, 0
    am = pre_pat.search(ir)
    if not am:
        raise ValueError('hud_glitch_compose_eye: found post-swirl cb1[53] block without pre-swirl half block')
    u_raw = am.group(3)
    pre_mul_dst, pre_mul_src = am.group(5), am.group(6)
    ir = (
        ir[:am.start()]
        + am.group(1)
        + f'  {pre_mul_dst} = fmul fast float {pre_mul_src}, 1.000000e+00\n'
        + am.group(7)
        + ir[am.end():]
    )
    pm = post_pat.search(ir)
    if not pm:
        raise ValueError('hud_glitch_compose_eye: post-swirl block vanished')
    v_dst, v_src = pm.group(1), pm.group(2)
    slot_a, slot_b = pm.group(3), pm.group(4)
    cmp_dst, add_dst, u_src, sel_dst = pm.group(5), pm.group(6), pm.group(7), pm.group(8)
    fixed_post = (
        f'  {v_dst} = fmul fast float {v_src}, 1.000000e+00\n'
        f'  {slot_a} = fmul fast float {u_src}, 5.000000e-01\n'
        f'  {slot_b} = fadd fast float {slot_a}, 5.000000e-01\n'
        f'  {cmp_dst} = fcmp fast oge float {u_raw}, 5.000000e-01\n'
        f'  {add_dst} = fadd fast float {slot_a}, 5.000000e-01\n'
        f'  {sel_dst} = select i1 {cmp_dst}, float {add_dst}, float {slot_a}\n'
    )
    ir = ir[:pm.start()] + fixed_post + ir[pm.end():]
    return ir, 2


def blood_refract_eye(ir):
    """blood_transparent.mt PS stereo refraction bug (b43d31443cc21a38, e8c93dd49ee597bb):
    Maps SV_Position.x into doubled per-eye width `[0, W_full)` and then feeds that doubled X directly
    into `textureLoad(t32, 0, x - 10 + n.x * 20, ...)` against the SBS scene color target, stretching
    both eyes across each eye's blood refraction on damage/death!
    Fix: index `t32` from actual SBS `SV_Position.x` (clamped inside the pixel's own eye half when
    `cb0[32].x != 0` so the +-10 px refraction never crosses the eye seam)."""
    if '!"ps"' not in ir:
        return ir, 0
    b0, b1 = cbv_handle(ir, 0), cbv_handle(ir, 1)
    if not b0 or not b1:
        return ir, 0
    top_pat = re.compile(
        r'(?m)^  (%\d+) = call float @dx\.op\.loadInput\.f32\(i32 4, i32 0, i32 0, i8 0, i32 undef\)[^\n]*\n'
        r'  (%\d+) = call float @dx\.op\.loadInput\.f32\(i32 4, i32 0, i32 0, i8 1, i32 undef\)[^\n]*\n'
        r'  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' + re.escape(b0) + r', i32 32\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \3, 0\n'
        r'  (%\d+) = icmp eq i32 \4, 0\n'
        r'  br i1 \5, label (%(\d+)), label (%\d+)\n\n'
        r'; <label>:\d+[^\n]*\n'
        r'  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' + re.escape(b0) + r', i32 11\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \9, 3\n'
        r'  (%\d+) = icmp eq i32 \10, 0\n'
        r'  br i1 \11, label (%(\d+)), label (%(\d+))\n\n'
        r'; <label>:\13[^\n]*\n'
        r'  (%\d+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(b0) + r', i32 3\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 \16, 0\n'
        r'  (%\d+) = fmul fast float \17, 5\.000000e-01\n'
        r'  (%\d+) = fcmp fast oge float \1, \18\n'
        r'  (%\d+) = fsub fast float \1, \18\n'
        r'  (%\d+) = select i1 \19, float \20, float \1\n'
        r'  (%\d+) = fmul fast float \21, 2\.000000e\+00\n'
        r'  br label \6\n\n'
        r'; <label>:\15[^\n]*\n'
        r'  (%\d+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(b1) + r', i32 47\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 \23, 0\n'
        r'  (%\d+) = fcmp fast oge float \1, \24\n'
        r'  (%\d+) = fsub fast float \1, \24\n'
        r'  (%\d+) = select i1 \25, float \26, float \1\n'
        r'  (%\d+) = fmul fast float \27, 2\.000000e\+00\n'
        r'  br label \6\n\n'
        r'; <label>:\7[^\n]*\n'
        r'(  (%\d+) = phi float \[ \28, \14 \], \[ \22, \12 \], \[ \1, %0 \])'
    )
    tm = top_pat.search(ir)
    if not tm:
        return ir, 0
    sv_x, sv_y, is_mono = tm.group(1), tm.group(2), tm.group(5)
    phi_val = tm.group(30)
    refract_pat = re.compile(
        r'(?m)^  (%\d+) = fptosi float ' + re.escape(phi_val) + r' to i32\n'
        r'  (%\d+) = fptosi float ' + re.escape(sv_y) + r' to i32\n'
        r'  (%\d+) = sitofp i32 \1 to float\n'
        r'  (%\d+) = sitofp i32 \2 to float\n'
        r'  (%\d+) = fmul fast float (%\d+), 2\.000000e\+01\n'
        r'  (%\d+) = fmul fast float (%\d+), 2\.000000e\+01\n'
        r'  (%\d+) = fadd fast float \3, -1\.000000e\+01\n'
        r'  (%\d+) = fadd fast float \9, \5\n'
        r'  (%\d+) = fadd fast float \4, -1\.000000e\+01\n'
        r'  (%\d+) = fadd fast float \11, \7\n'
        r'  (%\d+) = fptoui float \10 to i32\n'
        r'  (%\d+) = fptoui float \12 to i32\n'
        r'(  %\d+ = call %dx\.types\.ResRet\.f32 @dx\.op\.textureLoad\.f32\(i32 66, %dx\.types\.Handle %\d+, i32 0, i32 \13, i32 \14,)'
    )
    rm = refract_pat.search(ir)
    if not rm:
        return ir, 0

    # Carry `%bl.half` (eye split X) and `%bl.right` (pixel eye) from the top block.
    drs_blk, nodrs_blk = tm.group(14), tm.group(12)
    half_drs, half_nodrs = tm.group(24), tm.group(18)
    cmp_drs, cmp_nodrs = tm.group(25), tm.group(19)
    phi_line = tm.group(29)
    extra_phis = (
        phi_line
        + f'\n  %bl.half = phi float [ {half_drs}, {drs_blk} ], [ {half_nodrs}, {nodrs_blk} ], [ 0.000000e+00, %0 ]'
        + f'\n  %bl.right = phi i1 [ {cmp_drs}, {drs_blk} ], [ {cmp_nodrs}, {nodrs_blk} ], [ false, %0 ]'
    )
    ir = ir[:tm.start(29)] + extra_phis + ir[tm.end(29):]

    rm = refract_pat.search(ir)
    if not rm:
        raise ValueError('blood_refract_eye: refraction block vanished')
    ix, iy, fx, fy = rm.group(1), rm.group(2), rm.group(3), rm.group(4)
    ox, nx, oy, ny = rm.group(5), rm.group(6), rm.group(7), rm.group(8)
    x0, x1, y0, y1, ux, uy, tail = rm.group(9), rm.group(10), rm.group(11), rm.group(12), rm.group(13), rm.group(14), rm.group(15)
    fixed = (
        f'  {ix} = fptosi float {sv_x} to i32\n'
        f'  {iy} = fptosi float {sv_y} to i32\n'
        f'  {fx} = sitofp i32 {ix} to float\n'
        f'  {fy} = sitofp i32 {iy} to float\n'
        f'  {ox} = fmul fast float {nx}, 2.000000e+01\n'
        f'  {oy} = fmul fast float {ny}, 2.000000e+01\n'
        f'  {x0} = fadd fast float {fx}, -1.000000e+01\n'
        f'  {x1} = fadd fast float {x0}, {ox}\n'
        f'  %bl.full = fmul fast float %bl.half, 2.000000e+00\n'
        f'  %bl.min = select i1 %bl.right, float %bl.half, float 0.000000e+00\n'
        f'  %bl.max0 = select i1 %bl.right, float %bl.full, float %bl.half\n'
        f'  %bl.max = fadd fast float %bl.max0, -1.000000e+00\n'
        f'  %bl.lt = fcmp fast olt float {x1}, %bl.min\n'
        f'  %bl.c0 = select i1 %bl.lt, float %bl.min, float {x1}\n'
        f'  %bl.gt = fcmp fast ogt float %bl.c0, %bl.max\n'
        f'  %bl.c1 = select i1 %bl.gt, float %bl.max, float %bl.c0\n'
        f'  %bl.xf = select i1 {is_mono}, float {x1}, float %bl.c1\n'
        f'  {y0} = fadd fast float {fy}, -1.000000e+01\n'
        f'  {y1} = fadd fast float {y0}, {oy}\n'
        f'  {ux} = fptoui float %bl.xf to i32\n'
        f'  {uy} = fptoui float {y1} to i32\n'
        + tail
    )
    ir = ir[:rm.start()] + fixed + ir[rm.end():]
    return ir, 1


def underwater_composite_eye(ir):
    """2.51 underwater composite PS (static ps e0bdf1cf1687fdd7): drawn once fullscreen over both SBS halves,
    while b1 CameraShaderConsts still holds the right eye (kind == 2) from the preceding per-eye underwater
    volume draw. The shader folds SV_Position.x into eye-local [0, W) via (SV_Position.x >= W/2), computes
    4 jittered underwater blur taps, and then unfolds each tap back to SBS using `b1[53].y == 2` instead of
    the pixel's half -- so every left-eye pixel samples the right eye's scene color (t0) and volume (t2).
    Fix: carry the pixel's right-eye flag across the b0[32] fold as a phi and unfold every tap with it."""
    if '!"ps"' not in ir:
        return ir, 0
    b0, b1, b6 = cbv_handle(ir, 0), cbv_handle(ir, 1), cbv_handle(ir, 6)
    if not (b0 and b1 and b6) or cbv_handle(ir, 12) is not None:
        return ir, 0
    fold_pat = re.compile(
        r'(?m)^  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, '
        r'%dx\.types\.Handle ' + re.escape(b0) + r', i32 ' + str(HALVES_ROW) + r'\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \1, 0\n'
        r'  (%\d+) = icmp eq i32 \2, 0\n'
        r'  br i1 \3, label (%\d+), label (%(\d+))\n\n'
        r'; <label>:\6[^\n]*\n'
        r'  (%\d+) = fmul fast float (%\d+), 5\.000000e-01\n'
        r'  (%\d+) = fcmp fast oge float (%\d+), \7\n'
        r'  (%\d+) = fsub fast float \10, \7\n'
        r'  (%\d+) = select i1 \9, float \11, float \10\n'
        r'  (%\d+) = fmul fast float \12, 2\.000000e\+00\n'
        r'  br label \4\n\n'
        r'; <label>:\d+[^\n]*\n'
        r'(  %\d+ = phi float \[ \13, \5 \], \[ \10, (%\d+) \])'
    )
    fm = fold_pat.search(ir)
    if not fm:
        return ir, 0
    sbs_blk, full_w, right_flag, pred_blk = fm.group(5), fm.group(8), fm.group(9), fm.group(15)
    unfold_pat = re.compile(
        r'(?m)^(  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, '
        r'%dx\.types\.Handle ' + re.escape(b1) + r', i32 ' + str(KIND_ROW) + r'\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \2, ' + str(KIND_LANE) + r'\n)'
        r'  (%\d+) = icmp eq i32 \3, 2\n'
        r'(  (%\d+) = fadd fast float (%\d+), ' + re.escape(full_w) + r'\n'
        r'  (%\d+) = select i1 \4, float \6, float \7\n'
        r'  %\d+ = fmul(?: fast)? float \8, 5\.000000e-01)'
    )
    matches = list(unfold_pat.finditer(ir))
    if not matches:
        return ir, 0
    # Insert `%uw.right = phi i1` right after the fold's phi float.
    phi_line = fm.group(14)
    ir = ir[:fm.start(14)] + phi_line + f'\n  %uw.right = phi i1 [ {right_flag}, {sbs_blk} ], [ false, {pred_blk} ]' + ir[fm.end(14):]
    # Rewrite every `b1[53].y == 2` comparison in-place (preserving unnamed SSA numbering) to `%uw.right`.
    ir, n = unfold_pat.subn(r'\1  \4 = xor i1 %uw.right, false\n\5', ir)
    if n != len(matches):
        raise ValueError('underwater_composite_eye: expected %d unfolds, rewrote %d' % (len(matches), n))
    return ir, n


def underwater_volume_eye(ir):
    """2.51 underwater volume PS (static ps 2b345ba78bab4e67, successor to 2.5 4145873fbf34bf87):
    CDPR added a b0[32] SBS branch so frame_world skips it (dropping underwater_clarity), and used
    `b1[53].y == 2` / `b1[53].y == 1` for depth unfold and clip->world matrix selection. Replace both
    with the pixel's own right-eye flag from the top b0[32] fold (safe for both per-eye and fullscreen
    draws) so build() also restores underwater_clarity (0.5x on SV_Target.xy)."""
    if '!"ps"' not in ir:
        return ir, 0
    b0, b1, b6, b12 = cbv_handle(ir, 0), cbv_handle(ir, 1), cbv_handle(ir, 6), cbv_handle(ir, 12)
    if not (b0 and b1 and b6 and b12):
        return ir, 0
    # Require the 2.51 underwater volume signature: mono frame matrix b12[65] + per-eye b12[81]/b12[101]
    for row in (FRAME_WORLD_ROW, EYE_WORLD_ROWS[0], EYE_WORLD_ROWS[1]):
        if not re.search(r'cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(b12) + r', i32 ' + str(row) + r'\)', ir):
            return ir, 0
    fold_pat = re.compile(
        r'(?m)^  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, '
        r'%dx\.types\.Handle ' + re.escape(b0) + r', i32 ' + str(HALVES_ROW) + r'\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \1, 0\n'
        r'  (%\d+) = icmp eq i32 \2, 0\n'
        r'  br i1 \3, label (%\d+), label (%(\d+))\n\n'
        r'; <label>:\6[^\n]*\n'
        r'(?:  [^\n]*\n){1,16}?'
        r'  (%\d+) = fmul fast float %\d+, 5\.000000e-01\n'
        r'  (%\d+) = fcmp fast oge float (%\d+), \7\n'
        r'  (%\d+) = fsub fast float \9, \7\n'
        r'  (%\d+) = select i1 \8, float \10, float \9\n'
        r'  (%\d+) = fmul fast float \11, 2\.000000e\+00\n'
        r'(?:  [^\n]*\n){1,8}?'
        r'  br label \4\n\n'
        r'; <label>:\d+[^\n]*\n'
        r'(  (%\d+) = phi float \[ \12, \5 \], \[ \9, (%\d+) \])'
    )
    fm = fold_pat.search(ir)
    if not fm:
        return ir, 0
    sbs_blk, right_flag, phi_line, eye_x, pred_blk = fm.group(5), fm.group(8), fm.group(13), fm.group(14), fm.group(15)
    unfold_pat = re.compile(
        r'(?m)^(  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, '
        r'%dx\.types\.Handle ' + re.escape(b1) + r', i32 ' + str(KIND_ROW) + r'\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \2, ' + str(KIND_LANE) + r'\n)'
        r'  (%\d+) = icmp eq i32 \3, 2\n'
        r'(  (%\d+) = fadd fast float %\d+, ' + re.escape(eye_x) + r'\n'
        r'  (%\d+) = select i1 \4, float \6, float ' + re.escape(eye_x) + r'\n'
        r'  %\d+ = fmul(?: fast)? float \7, 5\.000000e-01)'
    )
    mat_pat = re.compile(
        r'(?m)^(  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, '
        r'%dx\.types\.Handle ' + re.escape(b1) + r', i32 ' + str(KIND_ROW) + r'\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \2, ' + str(KIND_LANE) + r'\n)'
        r'  (%\d+) = icmp eq i32 \3, 1\n'
        r'(  br i1 \4, label (%(\d+)), label (%\d+)\n\n'
        r'; <label>:\7[^\n]*\n'
        r'  %\d+ = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, '
        r'%dx\.types\.Handle ' + re.escape(b12) + r', i32 ' + str(EYE_WORLD_ROWS[0]) + r'\))'
    )
    if not unfold_pat.search(ir) or not mat_pat.search(ir):
        return ir, 0
    ir = ir[:fm.start(13)] + phi_line + f'\n  %uwv.right = phi i1 [ {right_flag}, {sbs_blk} ], [ false, {pred_blk} ]' + ir[fm.end(13):]
    ir, n1 = unfold_pat.subn(r'\1  \4 = xor i1 %uwv.right, false\n\5', ir)
    ir, n2 = mat_pat.subn(r'\1  \4 = xor i1 %uwv.right, true\n\5', ir)
    if n1 != 1 or n2 != 1:
        raise ValueError('underwater_volume_eye: rewrite mismatch (unfold=%d, mat=%d)' % (n1, n2))
    return ir, 2


def build(original):
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        ir = ham.disassemble(original, work)
        ir, sites = eye_lookups(ir)
        ir, seam = cloud_raymarch_seam(ir)
        sites += seam
        ir, world = frame_world(ir)
        ir, uwvol = underwater_volume_eye(ir)
        if world or uwvol:
            ir = underwater_clarity(ir)
        sites += world + uwvol
        ir, uwcomp = underwater_composite_eye(ir)
        sites += uwcomp
        ir, wet = eye_derivative_position(ir)
        sites += wet
        ir, cells = cell_side(ir)
        sites += cells
        ir, tetra_opt = opt_tetra_probes(ir)
        sites += tetra_opt
        ir, ccomp = cloud_composite_eye(ir)
        sites += ccomp
        ir, ctile = cloud_tile_classifier_eye(ir)
        sites += ctile
        ir, vdec = vision_decal_output_half(ir)
        sites += vdec
        ir, fign = foliage_ign_stabilize(ir)
        sites += fign
        ir, sglitch = screen_glitch_eye(ir)
        sites += sglitch
        ir, hglitch = hud_glitch_compose_eye(ir)
        sites += hglitch
        ir, brefract = blood_refract_eye(ir)
        sites += brefract
        if not sites:
            return None, 0
        container = ham.assemble(ir, work)
    if dc.dxil_hash(container) != container[4:20]:
        raise RuntimeError('validator output hash mismatch')
    return container, sites


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--shaders', type=Path, required=True, help='original compute shaders named <fnv1a>.dxil')
    parser.add_argument('--out', type=Path, required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    made = failed = 0
    for source in sorted(args.shaders.glob('*.dxil')):
        original = source.read_bytes()
        key = ham.fnv1a(original)
        if '%016x' % key != source.stem:
            raise RuntimeError('%s does not hash to its name' % source)
        try:
            patched, sites = build(original)
        except Exception as error:
            print('FAILED %016x: %s' % (key, error)); failed += 1; continue
        if patched is None:
            continue
        (args.out / ('%016x.dxil' % key)).write_bytes(patched)
        made += 1
        print('OK %016x: %d eye lookup(s), %d -> %d bytes' % (key, sites, len(original), len(patched)))
    print('%d twin(s), %d failed' % (made, failed))
    return 1 if failed else 0


if __name__ == '__main__':
    sys.exit(main())
