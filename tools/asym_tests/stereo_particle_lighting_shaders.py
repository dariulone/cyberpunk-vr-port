"""DPL (Decoupled Particle Lighting) stereo, eye-facing billboard, & perf optimizations (runtime group 11).

Four compute shaders in engine/staticshader_final.cache run the DPL pass:

1. DPL Stage 1 — Cull, Stereo Hi-Z Visibility & LOD Allocation (106f7eabf46d2ee7):
   - (a) Stereo visibility loop (ParticleTriangles.rdc, 2026-10-23): the native stereo Hi-Z
     loop requires BOTH eyes' visibility tests to pass, rejecting a particle visible to only
     one eye with LOD 6 (decoded by the VS as a 128x128 region at the atlas origin). Switch
     the loop to ANY eye visible.
   - (b) Eye-facing mode-0 billboards (ManualSave-542, 2026-12-12): asym_particles turns
     camera-facing billboard quads (mode 0) to face the eye position instead of the screen
     plane. Without the same eye-facing basis here, a large fog billboard whose centre passes
     just behind the camera plane (z_c < 0) is culled with LOD 6 in screen-plane space while
     its eye-facing corners swing +25 m into the view frustum and sample 4 unrelated 64x64
     atlas tiles at (0, 0) as blinding white blocks.

2. DPL Stage 3 — Tile Geometry Builder (e70958d5e5562506):
   - Uses the exact same eye-facing basis for mode-0 billboards when writing the 4 world
     corners into SDPLTileData, so DPL lighting evaluates on the actual eye-facing quad
     rather than a screen-plane quad.

3. DPL Stage 4 — ClearDplTexture (59fd6d656dc8f302):
   - Early-exits groups outside the 128x128x2 LOD-6 fallback region at (0, 0) instead of
     clearing the entire 2048x2048x2 (32 MB) atlas every frame (all LOD 0..5 tiles are fully
     overwritten by Stage 5). Implemented in tools/asym_tests/dpl_lighting_opt.py.

4. DPL Stage 5 — SDPLComputeLighting (f6683cdf6641e03e):
   - Preserves the near-plane frustum clamp + /w4 perspective-divide fix (ManualSave-542) and
     applies lossless DXIL optimizations (uniform sun early-out before CSM/distant/cloud
     shadows, alloca elimination, in-frustum InvVP fast-path + VP*InvVP roundtrip removal,
     lazy LightParams loading & fast range/BRDF culling, hardware Rsqrt, direct-wpos unified
     env-probe loop) plus binocular stereo reuse (Pass 1 mirrors in-Left-frustum texels to
     slice 1; Pass 2 early-exits). Implemented in tools/asym_tests/dpl_lighting_opt.py.

Originals come from engine/staticshader_final.cache (extract_shader_cache.py). Output belongs
in src/Shaders/stereo_particle_lighting (runtime group 11).
"""
import argparse
from pathlib import Path
import re
import struct
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'hidden_area_tests'))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import ham_shaders as ham
import dxil_container as dc
import dpl_lighting_opt as dpl_opt

KEY_CULL = 0x106f7eabf46d2ee7
KEY_BUILD = 0xe70958d5e5562506
KEY_CLEAR = dpl_opt.KEY_CLEAR
KEY_LIGHT = dpl_opt.KEY_LIGHT
KEY = KEY_CULL  # backward-compatible alias


def lit(v):
    v, = struct.unpack('<f', struct.pack('<f', v))
    return '0x%016X' % struct.unpack('<Q', struct.pack('<d', v))[0]


def either_eye(ir):
    # %1191: this eye's nearest particle depth < conservative Hi-Z depth.
    # %1192: advance the eye loop; %1195: exit and select why it stopped.
    # %1196: true when the loop stopped early, false after testing both eyes.
    # %1246 allocates a LOD; %1261 joins the rejected-LOD (6) paths.
    if ir.count('%1196 = phi i1 [ true, %1009 ], [ false, %1192 ]') != 1:
        raise ValueError('Unexpected stereo visibility loop exit')
    for old, new in [
        ('br i1 %1191, label %1192, label %1195',
         'br i1 %1191, label %1195, label %1192'),
        ('br i1 %1196, label %1261, label %1246',
         'br i1 %1196, label %1246, label %1261'),
    ]:
        if ir.count(old) != 1:
            raise ValueError('Unexpected particle allocator: ' + old)
        ir = ir.replace(old, new)
    return ir


def eye_facing_mode0(ir):
    """Replace the 4 unrolled mode-0 screen-plane billboard basis blocks (b1[40], b1[42])
    with the exact eye-facing basis used by tools/asym_tests/particle_facing_shaders.py."""
    m_b1 = re.search(
        r'(?m)^  (%\d+) = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 2, i32 \d+, i32 1, i1 false\)',
        ir,
    )
    if not m_b1:
        raise ValueError('No b1 camera cbuffer handle found')
    b1 = m_b1.group(1)

    # Match each of the 4 unrolled mode-0 blocks and its immediately preceding sphere/vertical
    # eye-facing sibling (which already subtracts the corner's particle centre from b1[36])
    # plus the immediately following merge block with its 6 axis phi nodes.
    pat = re.compile(
        r'(?m)'
        r'^; <label>:(\d+)\s+; preds = %\d+\n'
        r'  %\d+ = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(b1) + r', i32 36\).*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 %\d+, 0\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 %\d+, 1\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 %\d+, 2\n'
        r'  %\d+ = fsub fast float \2, (%\d+)\n'
        r'  %\d+ = fsub fast float \3, (%\d+)\n'
        r'  %\d+ = fsub fast float \4, (%\d+)\n'
        r'(?:.*\n){15,40}?'
        r'^; <label>:(\d+)\s+; preds = %\d+\n'
        r'(  %\d+ = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(b1) + r', i32 40\).*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 %\d+, 0\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 %\d+, 1\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 %\d+, 2\n'
        r'  %\d+ = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(b1) + r', i32 42\).*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 %\d+, 0\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 %\d+, 1\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 %\d+, 2\n)'
        r'(  br label %(\d+)\n\n'
        r'; <label>:\17\s+; preds = %\8, %\d+, %\1\n)'
        r'(  %\d+ = phi float \[ \10, %\8 \],.*\n'
        r'  %\d+ = phi float \[ \11, %\8 \],.*\n'
        r'  %\d+ = phi float \[ \12, %\8 \],.*\n'
        r'  %\d+ = phi float \[ \13, %\8 \],.*\n'
        r'  %\d+ = phi float \[ \14, %\8 \],.*\n'
        r'  %\d+ = phi float \[ \15, %\8 \],.*\n)'
    )

    matches = list(pat.finditer(ir))
    if len(matches) != 4:
        raise ValueError(f'Expected 4 mode-0 billboard blocks, found {len(matches)}')

    # Apply replacements from back to front so string spans remain valid.
    for idx, m in reversed(list(enumerate(matches))):
        cx, cy, cz = m.group(5), m.group(6), m.group(7)
        bb0 = m.group(8)
        rx, ry, rz = m.group(10), m.group(11), m.group(12)
        ux, uy, uz = m.group(13), m.group(14), m.group(15)
        q = f'%pf{idx}.'
        L = []
        op = lambda name, o, a, b: L.append(f'  {q}{name} = {o} fast float {a}, {b}')
        # Load eye (b1[36]) and camera forward (b1[41]); right0 and up0 are already loaded above.
        L.append(f'  {q}le = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {b1}, i32 36)')
        L.append(f'  {q}lf = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {b1}, i32 41)')
        for ci, ax in enumerate('xyz'):
            L.append(f'  {q}e{ax} = extractvalue %dx.types.CBufRet.f32 {q}le, {ci}')
            L.append(f'  {q}g{ax} = extractvalue %dx.types.CBufRet.f32 {q}lf, {ci}')
        # f = normalize(centre - eye)
        for cval, ax in ((cx, 'x'), (cy, 'y'), (cz, 'z')):
            op('d' + ax, 'fsub', cval, q + 'e' + ax)
        L.append(f'  {q}dd = call float @dx.op.dot3.f32(i32 55, float {q}dx, float {q}dy, float {q}dz, float {q}dx, float {q}dy, float {q}dz)')
        op('ddm', 'fadd', q + 'dd', lit(1e-12))
        L.append(f'  {q}di = call float @dx.op.unary.f32(i32 25, float {q}ddm)')
        for ax in 'xyz':
            op('f' + ax, 'fmul', q + 'd' + ax, q + 'di')
        # up = normalize(Z - f * f.z), or camera up projected off f near the poles
        op('zx', 'fmul', q + 'fx', q + 'fz')
        op('zy', 'fmul', q + 'fy', q + 'fz')
        op('zz', 'fmul', q + 'fz', q + 'fz')
        op('wx', 'fsub', '-0.000000e+00', q + 'zx')
        op('wy', 'fsub', '-0.000000e+00', q + 'zy')
        op('wz', 'fsub', '1.000000e+00', q + 'zz')
        L.append(f'  {q}cu = call float @dx.op.dot3.f32(i32 55, float {q}fx, float {q}fy, float {q}fz, float {ux}, float {uy}, float {uz})')
        for uval, ax in ((ux, 'x'), (uy, 'y'), (uz, 'z')):
            op('k' + ax, 'fmul', q + 'f' + ax, q + 'cu')
            op('v' + ax, 'fsub', uval, q + 'k' + ax)
        L.append(f'  {q}ww = call float @dx.op.dot3.f32(i32 55, float {q}wx, float {q}wy, float {q}wz, float {q}wx, float {q}wy, float {q}wz)')
        L.append(f'  {q}pole = fcmp fast olt float {q}ww, {lit(1e-4)}')
        for ax in 'xyz':
            L.append(f'  {q}h{ax} = select i1 {q}pole, float {q}v{ax}, float {q}w{ax}')
        L.append(f'  {q}hh = call float @dx.op.dot3.f32(i32 55, float {q}hx, float {q}hy, float {q}hz, float {q}hx, float {q}hy, float {q}hz)')
        op('hhm', 'fadd', q + 'hh', lit(1e-12))
        L.append(f'  {q}hi = call float @dx.op.unary.f32(i32 25, float {q}hhm)')
        for ax in 'xyz':
            op('n' + ax, 'fmul', q + 'h' + ax, q + 'hi')
        # Handedness of the camera basis: s = sign(dot(cross(right0, up0), forward0))
        op('c1', 'fmul', ry, uz); op('c2', 'fmul', rz, uy); op('cx', 'fsub', q + 'c1', q + 'c2')
        op('c3', 'fmul', rz, ux); op('c4', 'fmul', rx, uz); op('cy', 'fsub', q + 'c3', q + 'c4')
        op('c5', 'fmul', rx, uy); op('c6', 'fmul', ry, ux); op('cz', 'fsub', q + 'c5', q + 'c6')
        L.append(f'  {q}hs = call float @dx.op.dot3.f32(i32 55, float {q}cx, float {q}cy, float {q}cz, float {q}gx, float {q}gy, float {q}gz)')
        L.append(f'  {q}neg = fcmp fast olt float {q}hs, 0.000000e+00')
        L.append(f'  {q}s = select i1 {q}neg, float -1.000000e+00, float 1.000000e+00')
        # right = s * cross(up, f)
        op('a1', 'fmul', q + 'ny', q + 'fz'); op('a2', 'fmul', q + 'nz', q + 'fy'); op('ax0', 'fsub', q + 'a1', q + 'a2')
        op('a3', 'fmul', q + 'nz', q + 'fx'); op('a4', 'fmul', q + 'nx', q + 'fz'); op('ay0', 'fsub', q + 'a3', q + 'a4')
        op('a5', 'fmul', q + 'nx', q + 'fy'); op('a6', 'fmul', q + 'ny', q + 'fx'); op('az0', 'fsub', q + 'a5', q + 'a6')
        for ax in 'xyz':
            op('t' + ax, 'fmul', q + 'a' + ax + '0', q + 's')

        phis = m.group(18)
        for old_v, new_v in (
            (rx, q + 'tx'), (ry, q + 'ty'), (rz, q + 'tz'),
            (ux, q + 'nx'), (uy, q + 'ny'), (uz, q + 'nz'),
        ):
            old_tok = f'[ {old_v}, %{bb0} ]'
            new_tok = f'[ {new_v}, %{bb0} ]'
            if phis.count(old_tok) != 1:
                raise ValueError(f'Expected 1 phi operand {old_tok} in corner {idx}')
            phis = phis.replace(old_tok, new_tok, 1)

        insert_pos = m.end(9)
        phi_start, phi_end = m.start(18), m.end(18)
        ir = ir[:insert_pos] + '\n'.join(L) + '\n' + ir[insert_pos:phi_start] + phis + ir[phi_end:]

    return ir


def fix_lighting_near_clamp(ir):
    """Fix SDPLComputeLighting (Stage 5) frustum clamp when clip.w < z_near (including <= 0):
    1. Use safe positive denom = max(clip.w, max(clip.z, 1e-4)) instead of raw clip.w.
    2. Clamp ndc.z to [0.0, 1.0] instead of [-1.0, 1.0].
    3. Load InvViewProj row 3 (b1[7]) and divide unprojected world pos by max(w_out, 1e-6).
    """
    m_b1 = re.search(
        r'(?m)^  (%\d+) = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 2, i32 \d+, i32 1, i1 false\)',
        ir,
    )
    if not m_b1:
        raise ValueError('No b1 camera cbuffer handle found in SDPLComputeLighting')
    b1 = m_b1.group(1)

    pat = re.compile(
        r'(?m)'
        r'(  %170 = fadd fast float %169, %154\n'
        r'  %171 = fsub fast float -0\.000000e\+00, %133\n'
        r'  %172 = fsub fast float -0\.000000e\+00, %134\n)'
        r'  %173 = fdiv fast float %158, %170\n'
        r'  %174 = fdiv fast float %162, %170\n'
        r'  %175 = fdiv fast float %166, %170\n'
        r'(  %176 = call float @dx\.op\.binary\.f32\(i32 35, float %173, float %171\).*\n'
        r'  %177 = call float @dx\.op\.binary\.f32\(i32 35, float %174, float %172\).*\n)'
        r'  %178 = call float @dx\.op\.binary\.f32\(i32 35, float %175, float -1\.000000e\+00\).*\n'
        r'(  %179 = call float @dx\.op\.binary\.f32\(i32 36, float %176, float %133\).*\n'
        r'  %180 = call float @dx\.op\.binary\.f32\(i32 36, float %177, float %134\).*\n'
        r'  %181 = call float @dx\.op\.binary\.f32\(i32 36, float %178, float 1\.000000e\+00\).*\n)'
        r'  %182 = fmul fast float %179, %170\n'
        r'  %183 = fmul fast float %180, %170\n'
        r'  %184 = fmul fast float %181, %170\n'
        r'((?:  %\d+ = .*\n){15})'
        r'  %200 = fmul fast float %186, %182\n'
        r'  %201 = call float @dx\.op\.tertiary\.f32\(i32 46, float %183, float %187, float %200\).*\n'
        r'  %202 = call float @dx\.op\.tertiary\.f32\(i32 46, float %184, float %188, float %201\).*\n'
        r'  %203 = call float @dx\.op\.tertiary\.f32\(i32 46, float %170, float %189, float %202\).*\n'
        r'  %204 = fmul fast float %191, %182\n'
        r'  %205 = call float @dx\.op\.tertiary\.f32\(i32 46, float %183, float %192, float %204\).*\n'
        r'  %206 = call float @dx\.op\.tertiary\.f32\(i32 46, float %184, float %193, float %205\).*\n'
        r'  %207 = call float @dx\.op\.tertiary\.f32\(i32 46, float %170, float %194, float %206\).*\n'
        r'  %208 = fmul fast float %196, %182\n'
        r'  %209 = call float @dx\.op\.tertiary\.f32\(i32 46, float %183, float %197, float %208\).*\n'
        r'  %210 = call float @dx\.op\.tertiary\.f32\(i32 46, float %184, float %198, float %209\).*\n'
        r'  %211 = call float @dx\.op\.tertiary\.f32\(i32 46, float %170, float %199, float %210\).*\n'
    )
    m = pat.search(ir)
    if not m:
        raise ValueError('Unexpected frustum clamp block in SDPLComputeLighting')

    q = '%dpl.'
    repl = (
        m.group(1)
        + f'  {q}cz = call float @dx.op.binary.f32(i32 35, float %166, float {lit(1e-4)})\n'
        + f'  {q}w = call float @dx.op.binary.f32(i32 35, float %170, float {q}cz)\n'
        + f'  %173 = fdiv fast float %158, {q}w\n'
        + f'  %174 = fdiv fast float %162, {q}w\n'
        + f'  %175 = fdiv fast float %166, {q}w\n'
        + m.group(2)
        + '  %178 = call float @dx.op.binary.f32(i32 35, float %175, float 0.000000e+00)\n'
        + m.group(3)
        + f'  %182 = fmul fast float %179, {q}w\n'
        + f'  %183 = fmul fast float %180, {q}w\n'
        + f'  %184 = fmul fast float %181, {q}w\n'
        + m.group(4)
        + '  %200 = fmul fast float %186, %182\n'
        + '  %201 = call float @dx.op.tertiary.f32(i32 46, float %183, float %187, float %200)\n'
        + '  %202 = call float @dx.op.tertiary.f32(i32 46, float %184, float %188, float %201)\n'
        + f'  %203 = call float @dx.op.tertiary.f32(i32 46, float {q}w, float %189, float %202)\n'
        + '  %204 = fmul fast float %191, %182\n'
        + '  %205 = call float @dx.op.tertiary.f32(i32 46, float %183, float %192, float %204)\n'
        + '  %206 = call float @dx.op.tertiary.f32(i32 46, float %184, float %193, float %205)\n'
        + f'  %207 = call float @dx.op.tertiary.f32(i32 46, float {q}w, float %194, float %206)\n'
        + '  %208 = fmul fast float %196, %182\n'
        + '  %209 = call float @dx.op.tertiary.f32(i32 46, float %183, float %197, float %208)\n'
        + '  %210 = call float @dx.op.tertiary.f32(i32 46, float %184, float %198, float %209)\n'
        + f'  %211 = call float @dx.op.tertiary.f32(i32 46, float {q}w, float %199, float %210)\n'
        # Load InvViewProj row 3 (b1[7]) and perspective-divide wpos by max(w4, 1e-6).
        + f'  {q}r7 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {b1}, i32 7)\n'
        + f'  {q}m30 = extractvalue %dx.types.CBufRet.f32 {q}r7, 0\n'
        + f'  {q}m31 = extractvalue %dx.types.CBufRet.f32 {q}r7, 1\n'
        + f'  {q}m32 = extractvalue %dx.types.CBufRet.f32 {q}r7, 2\n'
        + f'  {q}m33 = extractvalue %dx.types.CBufRet.f32 {q}r7, 3\n'
        + f'  {q}w0 = fmul fast float {q}m30, %182\n'
        + f'  {q}w1 = call float @dx.op.tertiary.f32(i32 46, float %183, float {q}m31, float {q}w0)\n'
        + f'  {q}w2 = call float @dx.op.tertiary.f32(i32 46, float %184, float {q}m32, float {q}w1)\n'
        + f'  {q}w4 = call float @dx.op.tertiary.f32(i32 46, float {q}w, float {q}m33, float {q}w2)\n'
        + f'  {q}w4s = call float @dx.op.binary.f32(i32 35, float {q}w4, float {lit(1e-6)})\n'
        + f'  {q}wx = fdiv fast float %203, {q}w4s\n'
        + f'  {q}wy = fdiv fast float %207, {q}w4s\n'
        + f'  {q}wz = fdiv fast float %211, {q}w4s\n'
    )
    after = ir[m.end():]
    for old_v, new_v in (('%203', q + 'wx'), ('%207', q + 'wy'), ('%211', q + 'wz')):
        after, n = re.subn(re.escape(old_v) + r'(?!\d)', new_v, after)
        if n < 10:
            raise ValueError(f'Expected >=10 downstream uses of {old_v}, replaced {n}')
    return ir[:m.start()] + repl + after


RECIPES = {
    KEY_CULL: ('DPL stage 1 cull/allocator (either-eye Hi-Z + eye-facing mode-0)',
               lambda ir: eye_facing_mode0(either_eye(ir))),
    KEY_BUILD: ('DPL stage 3 tile builder (eye-facing mode-0)',
                eye_facing_mode0),
    KEY_CLEAR: ('DPL stage 4 clear texture (128x128x2 LOD-6 fallback only)',
                dpl_opt.optimize_clear_dpl),
    KEY_LIGHT: ('DPL stage 5 lighting (near-plane clamp + lossless opt + binocular reuse)',
                lambda ir: dpl_opt.optimize_lighting(ir, binocular=True)),
}


def build(original, *, binocular=True):
    key = ham.fnv1a(original)
    if key not in RECIPES:
        raise ValueError('Unsupported DPL shader %016x; expected one of %s' % (
            key, ', '.join('%016x' % k for k in RECIPES)))
    _, transform = RECIPES[key]
    if key == KEY_LIGHT and not binocular:
        transform = lambda ir: dpl_opt.optimize_lighting(ir, binocular=False)
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        container = ham.assemble(transform(ham.disassemble(original, work)), work)
    if dc.dxil_hash(container) != container[4:20]:
        raise RuntimeError('DXIL validator output hash mismatch')
    return container


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--shaders', type=Path, required=True)
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--no-binocular', action='store_true',
                        help='Build Stage 5 lighting with Level 1 lossless opts only (no eye 1->2 reuse)')
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    for key, (desc, _) in RECIPES.items():
        original = (args.shaders / ('%016x.dxil' % key)).read_bytes()
        container = build(original, binocular=not args.no_binocular)
        (args.out / ('%016x.dxil' % key)).write_bytes(container)
        print('Validated %016x (%s): %d -> %d bytes' % (key, desc, len(original), len(container)))


if __name__ == '__main__':
    main()
