"""Lossless optimizer for ApplyBloomAndTonemapping (0x3583490) shaders in Cyberpunk 2077 2.51.

Covers all 15 active graphics shaders of the pass, outputting signed DXIL twins into
src/Shaders/stereo_bloom/ (bound under Engine Stereo via CyberpunkVR_StereoBloomPatch):

  1. Bloom Downsample Mip 1 (83848f96b80814d5):
     - Preserves stereo_bloom's HDR luminance normalization w = 1/(1+Y) in stereo and exact
       1/9 average in mono.
     - Unrolls the 9-tap loop (previously serialized with 66.8% LGSB + per-tap cb0[32]
       branch + duplicate cb6[0] reloads + 9x seam clamping).
     - Computes 5 unique X coords with seam clamp once, issues 9 SampleLevels in two
       pipelined waves (5 + 4) to keep VGPRs low (~100% occupancy), and simplifies the
       clamped tail.
  2. Bloom Downsample Mips 2..8 (5ab71b242c9643f0):
     - Same unrolled 5+4 pipelined 9-tap rewrite without per-tap branches/reloads.
  3. Bloom Upsample Mips 7..1 (f985a6fa24b26525):
     - Eliminates the stereo branch's two stack `alloca [4 x float]` arrays and 4-iter loop.
     - Branchless 2-X-coord seam clamp + 4 parallel SampleLevels + pre-scaled 0.25*cb6[1].
  4. All 12 Tonemapping PS permutations (7ed610db91b7da99 + 11 HDR/CA/t67/Dual-MRT siblings):
     - Converts Sample() on 1-mip t0/t1 to SampleLevel(..., 0.0) (no quad derivatives, HAM2-safe).
     - Moves vignette stereo-fold & coord math inside `if (cb6[9].x > 0.0)` and replaces
       software float `frem(2*x, W)` with exact integer fold (`2*x >= W ? 2*x - W : 2*x`).
     - Uniform scalar bypass for Film Grain (`(cb6[13].x|y|z|w) == 0`, skipping 3D hash +
       4-layer grain) and for the Depth-Stencil `t51` load (`!grain_on && cb6[12].x == -1`,
       skipping 17.64M `t51.Load`s + `t5/t6` mask checks + dead `lerp(..., 1.0)`).
     - Uniform scalar bypass for luminance-preserving blend (`cb6[1].w != 0.0`), replacing
       3x fdiv with 1x rcp when enabled.

Usage:
  py -3.13 -B tools/asym_tests/bloom_tonemap_opt.py \
      --shaders build/patchday/shaders-2.51/extracted/static \
      --out src/Shaders/stereo_bloom
"""
import argparse
import re
import struct
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'hidden_area_tests'))
import dxil_container as dc
import ham_shaders as ham

BLOOM_DOWN_MIP1 = 0x83848f96b80814d5
BLOOM_DOWN_REST = 0x5ab71b242c9643f0
BLOOM_UP = 0xf985a6fa24b26525

TONEMAP_KEYS = [
    0x7ed610db91b7da99, 0x63e78b3a4782aa66,
    0xe21974b3cec85c94, 0x56c5a2fab6a9ef70,
    0xc16c62053bea3426, 0xeb75c9c339771afe,
    0x31278b0119a842bd, 0x5c72569ff5163ba7,
    0x02b336c5a0af0af2, 0xa0bbeb2ca8b91a86,
    0x7747a784d280c474, 0x229aa373f5d8a2b2,
]

F_RET = '%dx.types.CBufRet.f32'
I_RET = '%dx.types.CBufRet.i32'
R_RET = '%dx.types.ResRet.f32'
RI_RET = '%dx.types.ResRet.i32'


def body_span(ir: str):
    """Return (after_open_brace, before_close_brace) inside `define void @...() { ... }`."""
    start, end = ham.function_body(ir)
    open_brace = ir.index('{\n', start) + 1
    return open_brace, end


def name_ssa(ir: str) -> str:
    """Convert numbered SSA values (%N) and numeric labels (; <label>:N) inside the function body
    to named SSA (%vN / LN:) and strip trailing DXIL comments so regexes stay concise and exact."""
    start, end = body_span(ir)
    body = ir[start:end]
    body = re.sub(r'(?m)^; <label>:(\d+)[^\n]*', r'L\1:', body)
    body = re.sub(r'(?m)  ;[^\n]*$', '', body)
    body = re.sub(r'\blabel %(\d+)\b', r'label %L\1', body)
    body = re.sub(r', %(\d+) \]', r', %L\1 ]', body)
    body = re.sub(r'%(\d+)\b', r'%v\1', body)
    if '%L0 ]' in body:
        body = '\nentry:' + body.replace('%L0 ]', '%entry ]')
    return ir[:start] + body + ir[end:]


def ensure_decl(ir: str, decl: str) -> str:
    """Insert an LLVM declare if not already present (placed right before attributes #0)."""
    fname = decl.split('@', 1)[1].split('(', 1)[0]
    if f'@{fname}(' in ir:
        return ir
    anchor = '\nattributes #0 ='
    if anchor not in ir:
        raise ValueError('attributes #0 not found for declaration insert')
    return ir.replace(anchor, f'\n{decl}\n{anchor}', 1)


# ---- 1 & 2. Bloom Downsample (83848f96 Mip 1 + 5ab71b24 Mips 2..8) -----------------------------------------

# Exact 9 tap offsets from @downsampleOffsets.v.1dim:
# (-1.7, +1.7), (0, +1.75), (+1.7, +1.7), (-1.75, 0), (0, 0), (+1.75, 0), (-1.7, -1.7), (0, -1.75), (+1.7, -1.7)
# Indices into X=[m175, m170, 0, p170, p175] and Y=[m175, m170, 0, p170, p175]:
DOWN_TAPS = [
    ('m170', 'p170'), ('zero', 'p175'), ('p170', 'p170'),
    ('m175', 'zero'), ('zero', 'zero'), ('p175', 'zero'),
    ('m170', 'm170'), ('zero', 'm175'), ('p170', 'm170'),
]


def _emit_seam_clamp(lines, pfx, u_base, dx, raw_u, out_name):
    """Exact stereo seam clamp from vanilla 83848f96 / 5ab71b24:
        t1 = (u_base < 0.5 && raw_u > 0.5 - dx) ? (raw_u - dx) : raw_u
        out = (u_base > 0.5 && t1 < 0.5 + dx) ? (t1 + dx) : t1
    """
    lines += [
        f'  %{pfx}.c1 = fcmp fast ogt float {raw_u}, %bd.hi',
        f'  %{pfx}.a1 = and i1 %bd.lt, %{pfx}.c1',
        f'  %{pfx}.s1 = fsub fast float {raw_u}, {dx}',
        f'  %{pfx}.t1 = select i1 %{pfx}.a1, float %{pfx}.s1, float {raw_u}',
        f'  %{pfx}.c2 = fcmp fast olt float %{pfx}.t1, %bd.lo',
        f'  %{pfx}.a2 = and i1 %bd.gt, %{pfx}.c2',
        f'  %{pfx}.s2 = fadd fast float %{pfx}.t1, {dx}',
        f'  {out_name} = select i1 %{pfx}.a2, float %{pfx}.s2, float %{pfx}.t1',
    ]


def opt_bloom_down(ir: str, is_mip1: bool) -> str:
    if '@downsampleOffsets.v.1dim' not in ir:
        raise ValueError('Not a bloom downsample shader')
    if is_mip1 and '@dx.op.dot3.f32' not in ir:
        raise ValueError('Expected mip1 downsample with dot3 luminance')
    if (not is_mip1) and '@dx.op.dot3.f32' in ir:
        raise ValueError('Expected mip2..8 downsample without dot3')

    # Drop the now-unused global offset array
    ir = re.sub(r'(?m)^@downsampleOffsets\.v\.1dim = .*\n\n?', '', ir)
    start, end = body_span(ir)

    # Constants: 1.7f = 0x3FFB333340000000, -1.7f = 0xBFFB333340000000, 1.75f = 1.750000e+00, 1/9 = 0x3FBC71C720000000
    C170 = '0x3FFB333340000000'
    C175 = '1.750000e+00'
    C1_9 = '0x3FBC71C720000000'
    CLUM_R = '0x3FD322D0E0000000'
    CLUM_G = '0x3FE2C8B440000000'
    CLUM_B = '0x3FBD2F1AA0000000'

    L = [
        '',
        '  %bd.t0 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 0, i32 0, i1 false)',
        '  %bd.s11 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 3, i32 0, i32 11, i1 false)',
        '  %bd.cb6 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 2, i32 1, i32 6, i1 false)',
        '  %bd.cb0 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 2, i32 0, i32 0, i1 false)',
        '  %bd.px = call float @dx.op.loadInput.f32(i32 4, i32 0, i32 0, i8 0, i32 undef)',
        '  %bd.py = call float @dx.op.loadInput.f32(i32 4, i32 0, i32 0, i8 1, i32 undef)',
        f'  %bd.c60 = call {F_RET} @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %bd.cb6, i32 0)',
        f'  %bd.dx = extractvalue {F_RET} %bd.c60, 0',
        f'  %bd.dy = extractvalue {F_RET} %bd.c60, 1',
        f'  %bd.iw = extractvalue {F_RET} %bd.c60, 2',
        f'  %bd.ih = extractvalue {F_RET} %bd.c60, 3',
        '  %bd.u = fmul fast float %bd.iw, %bd.px',
        '  %bd.v = fmul fast float %bd.ih, %bd.py',
        f'  %bd.c032 = call {I_RET} @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle %bd.cb0, i32 32)',
        f'  %bd.st = extractvalue {I_RET} %bd.c032, 0',
        '  %bd.st_on = icmp ne i32 %bd.st, 0',
        # Anchor line for HAM2 (ham_es_shaders.py): right before branching into stereo/mono
        '  %bd.ham_anchor = or i1 %bd.st_on, false',
        f'  %bd.c61 = call {F_RET} @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %bd.cb6, i32 1)',
    ]
    if is_mip1:
        L += [
            f'  %bd.ts = extractvalue {F_RET} %bd.c61, 0',
            f'  %bd.tb = extractvalue {F_RET} %bd.c61, 1',
        ]
    L += [
        f'  %bd.clamp = extractvalue {F_RET} %bd.c61, 2',
        # 5 Y coords shared by stereo & mono
        f'  %bd.dy170 = fmul fast float %bd.dy, {C170}',
        f'  %bd.dy175 = fmul fast float %bd.dy, {C175}',
        '  %bd.y_m175 = fsub fast float %bd.v, %bd.dy175',
        '  %bd.y_m170 = fsub fast float %bd.v, %bd.dy170',
        '  %bd.y_zero = fadd fast float %bd.v, 0.000000e+00',
        '  %bd.y_p170 = fadd fast float %bd.v, %bd.dy170',
        '  %bd.y_p175 = fadd fast float %bd.v, %bd.dy175',
        # 5 raw X coords shared by stereo & mono
        f'  %bd.dx170 = fmul fast float %bd.dx, {C170}',
        f'  %bd.dx175 = fmul fast float %bd.dx, {C175}',
        '  %bd.rx_m175 = fsub fast float %bd.u, %bd.dx175',
        '  %bd.rx_m170 = fsub fast float %bd.u, %bd.dx170',
        '  %bd.rx_zero = fadd fast float %bd.u, 0.000000e+00',
        '  %bd.rx_p170 = fadd fast float %bd.u, %bd.dx170',
        '  %bd.rx_p175 = fadd fast float %bd.u, %bd.dx175',
        '  br i1 %bd.st_on, label %bd.stereo, label %bd.mono',
        '',
        'bd.stereo:',
        '  %bd.lt = fcmp fast olt float %bd.u, 5.000000e-01',
        '  %bd.gt = fcmp fast ogt float %bd.u, 5.000000e-01',
        '  %bd.hi = fsub fast float 5.000000e-01, %bd.dx',
        '  %bd.lo = fadd fast float 5.000000e-01, %bd.dx',
    ]
    for k in ('m175', 'm170', 'zero', 'p170', 'p175'):
        _emit_seam_clamp(L, f'sc_{k}', '%bd.u', '%bd.dx', f'%bd.rx_{k}', f'%bd.sx_{k}')

    def emit_9taps(lines, pfx, x_pfx, hdr_norm):
        # Two waves: wave 0 = taps 0..4 (5 concurrent SampleLevels), wave 1 = taps 5..8 (4 concurrent SampleLevels)
        waves = [range(0, 5), range(5, 9)]
        ar, ag, ab, aw = '0.000000e+00', '0.000000e+00', '0.000000e+00', '0.000000e+00'
        for w_idx, idxs in enumerate(waves):
            # Issue all SampleLevels in this wave back-to-back
            for i in idxs:
                xk, yk = DOWN_TAPS[i]
                lines.append(
                    f'  %{pfx}.s{i} = call {R_RET} @dx.op.sampleLevel.f32('
                    f'i32 62, %dx.types.Handle %bd.t0, %dx.types.Handle %bd.s11, '
                    f'float %{x_pfx}_{xk}, float %bd.y_{yk}, float undef, float undef, '
                    f'i32 0, i32 0, i32 undef, float 0.000000e+00)'
                )
            # Extract & accumulate
            for i in idxs:
                lines += [
                    f'  %{pfx}.r{i} = extractvalue {R_RET} %{pfx}.s{i}, 0',
                    f'  %{pfx}.g{i} = extractvalue {R_RET} %{pfx}.s{i}, 1',
                    f'  %{pfx}.b{i} = extractvalue {R_RET} %{pfx}.s{i}, 2',
                ]
                if is_mip1:
                    lines += [
                        f'  %{pfx}.y{i} = call float @dx.op.dot3.f32(i32 55, float %{pfx}.r{i}, float %{pfx}.g{i}, float %{pfx}.b{i}, float {CLUM_R}, float {CLUM_G}, float {CLUM_B})',
                        f'  %{pfx}.t0_{i} = fmul fast float %bd.ts, %{pfx}.y{i}',
                        f'  %{pfx}.t1_{i} = fadd fast float %{pfx}.t0_{i}, %bd.tb',
                        f'  %{pfx}.t2_{i} = call float @dx.op.binary.f32(i32 35, float %{pfx}.t1_{i}, float 0.000000e+00)',
                        f'  %{pfx}.th{i} = call float @dx.op.binary.f32(i32 36, float %{pfx}.t2_{i}, float 1.000000e+00)',
                    ]
                    if hdr_norm:
                        lines += [
                            f'  %{pfx}.d{i} = fadd fast float %{pfx}.y{i}, 1.000000e+00',
                            f'  %{pfx}.hw{i} = fdiv fast float 1.000000e+00, %{pfx}.d{i}',
                            f'  %{pfx}.w{i} = fmul fast float %{pfx}.th{i}, %{pfx}.hw{i}',
                        ]
                        w_use = f'%{pfx}.w{i}'
                        if aw == '0.000000e+00':
                            aw = f'%{pfx}.hw{i}'
                        else:
                            lines.append(f'  %{pfx}.aw{i} = fadd fast float {aw}, %{pfx}.hw{i}')
                            aw = f'%{pfx}.aw{i}'
                    else:
                        w_use = f'%{pfx}.th{i}'
                    lines += [
                        f'  %{pfx}.cr{i} = fmul fast float {w_use}, %{pfx}.r{i}',
                        f'  %{pfx}.cg{i} = fmul fast float {w_use}, %{pfx}.g{i}',
                        f'  %{pfx}.cb{i} = fmul fast float {w_use}, %{pfx}.b{i}',
                    ]
                    vr, vg, vb = f'%{pfx}.cr{i}', f'%{pfx}.cg{i}', f'%{pfx}.cb{i}'
                else:
                    vr, vg, vb = f'%{pfx}.r{i}', f'%{pfx}.g{i}', f'%{pfx}.b{i}'
                if ar == '0.000000e+00':
                    ar, ag, ab = vr, vg, vb
                else:
                    lines += [
                        f'  %{pfx}.ar{i} = fadd fast float {ar}, {vr}',
                        f'  %{pfx}.ag{i} = fadd fast float {ag}, {vg}',
                        f'  %{pfx}.ab{i} = fadd fast float {ab}, {vb}',
                    ]
                    ar, ag, ab = f'%{pfx}.ar{i}', f'%{pfx}.ag{i}', f'%{pfx}.ab{i}'
        if is_mip1 and hdr_norm:
            lines.append(f'  %{pfx}.norm = fdiv fast float 1.000000e+00, {aw}')
            norm = f'%{pfx}.norm'
        else:
            norm = C1_9
        lines += [
            f'  %{pfx}.fr = fmul fast float {ar}, {norm}',
            f'  %{pfx}.fg = fmul fast float {ag}, {norm}',
            f'  %{pfx}.fb = fmul fast float {ab}, {norm}',
        ]
        return f'%{pfx}.fr', f'%{pfx}.fg', f'%{pfx}.fb'

    sr, sg, sb = emit_9taps(L, 'st', 'bd.sx', hdr_norm=is_mip1)
    L += ['  br label %bd.join', '', 'bd.mono:']
    mr, mg, mb = emit_9taps(L, 'mn', 'bd.rx', hdr_norm=False)
    L += [
        '  br label %bd.join',
        '',
        'bd.join:',
        f'  %bd.r = phi float [ {sr}, %bd.stereo ], [ {mr}, %bd.mono ]',
        f'  %bd.g = phi float [ {sg}, %bd.stereo ], [ {mg}, %bd.mono ]',
        f'  %bd.b = phi float [ {sb}, %bd.stereo ], [ {mb}, %bd.mono ]',
        '  %bd.mgb = call float @dx.op.binary.f32(i32 35, float %bd.g, float %bd.b)',
        '  %bd.mx = call float @dx.op.binary.f32(i32 35, float %bd.r, float %bd.mgb)',
        '  %bd.ov = fcmp fast ogt float %bd.mx, %bd.clamp',
        '  %bd.mn = call float @dx.op.binary.f32(i32 36, float %bd.mx, float %bd.clamp)',
        '  %bd.dm = call float @dx.op.binary.f32(i32 35, float %bd.mx, float 0x3E7AD7F2A0000000)',
        '  %bd.rc = fdiv fast float 1.000000e+00, %bd.dm',
        '  %bd.sc0 = fmul fast float %bd.rc, %bd.mn',
        '  %bd.sc = select i1 %bd.ov, float %bd.sc0, float 1.000000e+00',
        '  %bd.r1 = fmul fast float %bd.r, %bd.sc',
        '  %bd.g1 = fmul fast float %bd.g, %bd.sc',
        '  %bd.b1 = fmul fast float %bd.b, %bd.sc',
        '  %bd.r2 = call float @dx.op.binary.f32(i32 35, float %bd.r1, float 0.000000e+00)',
        '  %bd.g2 = call float @dx.op.binary.f32(i32 35, float %bd.g1, float 0.000000e+00)',
        '  %bd.b2 = call float @dx.op.binary.f32(i32 35, float %bd.b1, float 0.000000e+00)',
        '  %bd.ri = bitcast float %bd.r2 to i32',
        '  %bd.gi = bitcast float %bd.g2 to i32',
        '  %bd.bi = bitcast float %bd.b2 to i32',
        '  %bd.ri2 = add i32 %bd.ri, 65536',
        '  %bd.gi2 = add i32 %bd.gi, 65536',
        '  %bd.bi2 = add i32 %bd.bi, 131072',
        '  %bd.ro = bitcast i32 %bd.ri2 to float',
        '  %bd.go = bitcast i32 %bd.gi2 to float',
        '  %bd.bo = bitcast i32 %bd.bi2 to float',
        '  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 0, float %bd.ro)',
        '  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 1, float %bd.go)',
        '  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 2, float %bd.bo)',
        '  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 3, float 1.000000e+00)',
        '  ret void',
    ]
    return ir[:start] + '\n'.join(L) + ir[end:]


# ---- 3. Bloom Upsample (f985a6fa24b26525) ------------------------------------------------------------------

def opt_bloom_up(ir: str) -> str:
    if '%PIX = type { <2 x float>, <2 x float>, <4 x float> }' not in ir:
        raise ValueError('Not bloom upsample shader')
    start, end = body_span(ir)
    L = [
        '',
        '  %bu.t0 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 0, i32 0, i1 false)',
        '  %bu.s11 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 3, i32 0, i32 11, i1 false)',
        '  %bu.cb6 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 2, i32 1, i32 6, i1 false)',
        '  %bu.cb0 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 2, i32 0, i32 0, i1 false)',
        '  %bu.px = call float @dx.op.loadInput.f32(i32 4, i32 0, i32 0, i8 0, i32 undef)',
        '  %bu.py = call float @dx.op.loadInput.f32(i32 4, i32 0, i32 0, i8 1, i32 undef)',
        f'  %bu.c60 = call {F_RET} @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %bu.cb6, i32 0)',
        f'  %bu.dx = extractvalue {F_RET} %bu.c60, 0',
        f'  %bu.dy = extractvalue {F_RET} %bu.c60, 1',
        f'  %bu.iw = extractvalue {F_RET} %bu.c60, 2',
        f'  %bu.ih = extractvalue {F_RET} %bu.c60, 3',
        '  %bu.u = fmul fast float %bu.iw, %bu.px',
        '  %bu.v = fmul fast float %bu.ih, %bu.py',
        f'  %bu.c032 = call {I_RET} @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle %bu.cb0, i32 32)',
        f'  %bu.st = extractvalue {I_RET} %bu.c032, 0',
        '  %bu.st_on = icmp ne i32 %bu.st, 0',
        '  %bu.hx = fmul fast float %bu.dx, 5.000000e-01',
        '  %bu.hy = fmul fast float %bu.dy, 5.000000e-01',
        '  %bu.ru0 = fsub fast float %bu.u, %bu.hx',
        '  %bu.ru1 = fadd fast float %bu.u, %bu.hx',
        '  %bu.v0 = fsub fast float %bu.v, %bu.hy',
        '  %bu.v1 = fadd fast float %bu.v, %bu.hy',
        # Branchless stereo seam clamp on u0 & u1 ONCE (zero alloca, zero loop!)
        '  %bu.lt = fcmp fast olt float %bu.u, 5.000000e-01',
        '  %bu.gt = fcmp fast ogt float %bu.u, 5.000000e-01',
        '  %bu.hi = fsub fast float 5.000000e-01, %bu.dx',
        '  %bu.lo = fadd fast float 5.000000e-01, %bu.dx',
        '  %bu.lt_st = and i1 %bu.lt, %bu.st_on',
        '  %bu.gt_st = and i1 %bu.gt, %bu.st_on',
        # clamp u0
        '  %bu.u0c1 = fcmp fast ogt float %bu.ru0, %bu.hi',
        '  %bu.u0a1 = and i1 %bu.lt_st, %bu.u0c1',
        '  %bu.u0s1 = fsub fast float %bu.ru0, %bu.dx',
        '  %bu.u0t1 = select i1 %bu.u0a1, float %bu.u0s1, float %bu.ru0',
        '  %bu.u0c2 = fcmp fast olt float %bu.u0t1, %bu.lo',
        '  %bu.u0a2 = and i1 %bu.gt_st, %bu.u0c2',
        '  %bu.u0s2 = fadd fast float %bu.u0t1, %bu.dx',
        '  %bu.u0 = select i1 %bu.u0a2, float %bu.u0s2, float %bu.u0t1',
        # clamp u1
        '  %bu.u1c1 = fcmp fast ogt float %bu.ru1, %bu.hi',
        '  %bu.u1a1 = and i1 %bu.lt_st, %bu.u1c1',
        '  %bu.u1s1 = fsub fast float %bu.ru1, %bu.dx',
        '  %bu.u1t1 = select i1 %bu.u1a1, float %bu.u1s1, float %bu.ru1',
        '  %bu.u1c2 = fcmp fast olt float %bu.u1t1, %bu.lo',
        '  %bu.u1a2 = and i1 %bu.gt_st, %bu.u1c2',
        '  %bu.u1s2 = fadd fast float %bu.u1t1, %bu.dx',
        '  %bu.u1 = select i1 %bu.u1a2, float %bu.u1s2, float %bu.u1t1',
        # 4 parallel SampleLevels back-to-back!
        f'  %bu.s0 = call {R_RET} @dx.op.sampleLevel.f32(i32 62, %dx.types.Handle %bu.t0, %dx.types.Handle %bu.s11, float %bu.u0, float %bu.v0, float undef, float undef, i32 0, i32 0, i32 undef, float 0.000000e+00)',
        f'  %bu.s1 = call {R_RET} @dx.op.sampleLevel.f32(i32 62, %dx.types.Handle %bu.t0, %dx.types.Handle %bu.s11, float %bu.u1, float %bu.v0, float undef, float undef, i32 0, i32 0, i32 undef, float 0.000000e+00)',
        f'  %bu.s2 = call {R_RET} @dx.op.sampleLevel.f32(i32 62, %dx.types.Handle %bu.t0, %dx.types.Handle %bu.s11, float %bu.u0, float %bu.v1, float undef, float undef, i32 0, i32 0, i32 undef, float 0.000000e+00)',
        f'  %bu.s3 = call {R_RET} @dx.op.sampleLevel.f32(i32 62, %dx.types.Handle %bu.t0, %dx.types.Handle %bu.s11, float %bu.u1, float %bu.v1, float undef, float undef, i32 0, i32 0, i32 undef, float 0.000000e+00)',
        f'  %bu.c61 = call {F_RET} @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %bu.cb6, i32 1)',
        f'  %bu.t0r = extractvalue {R_RET} %bu.s0, 0',
        f'  %bu.t0g = extractvalue {R_RET} %bu.s0, 1',
        f'  %bu.t0b = extractvalue {R_RET} %bu.s0, 2',
        f'  %bu.t1r = extractvalue {R_RET} %bu.s1, 0',
        f'  %bu.t1g = extractvalue {R_RET} %bu.s1, 1',
        f'  %bu.t1b = extractvalue {R_RET} %bu.s1, 2',
        f'  %bu.t2r = extractvalue {R_RET} %bu.s2, 0',
        f'  %bu.t2g = extractvalue {R_RET} %bu.s2, 1',
        f'  %bu.t2b = extractvalue {R_RET} %bu.s2, 2',
        f'  %bu.t3r = extractvalue {R_RET} %bu.s3, 0',
        f'  %bu.t3g = extractvalue {R_RET} %bu.s3, 1',
        f'  %bu.t3b = extractvalue {R_RET} %bu.s3, 2',
        '  %bu.r01 = fadd fast float %bu.t0r, %bu.t1r',
        '  %bu.g01 = fadd fast float %bu.t0g, %bu.t1g',
        '  %bu.b01 = fadd fast float %bu.t0b, %bu.t1b',
        '  %bu.r23 = fadd fast float %bu.t2r, %bu.t3r',
        '  %bu.g23 = fadd fast float %bu.t2g, %bu.t3g',
        '  %bu.b23 = fadd fast float %bu.t2b, %bu.t3b',
        '  %bu.sr = fadd fast float %bu.r01, %bu.r23',
        '  %bu.sg = fadd fast float %bu.g01, %bu.g23',
        '  %bu.sb = fadd fast float %bu.b01, %bu.b23',
        f'  %bu.wr0 = extractvalue {F_RET} %bu.c61, 0',
        f'  %bu.wg0 = extractvalue {F_RET} %bu.c61, 1',
        f'  %bu.wb0 = extractvalue {F_RET} %bu.c61, 2',
        '  %bu.wr = fmul fast float %bu.wr0, 2.500000e-01',
        '  %bu.wg = fmul fast float %bu.wg0, 2.500000e-01',
        '  %bu.wb = fmul fast float %bu.wb0, 2.500000e-01',
        '  %bu.fr = fmul fast float %bu.sr, %bu.wr',
        '  %bu.fg = fmul fast float %bu.sg, %bu.wg',
        '  %bu.fb = fmul fast float %bu.sb, %bu.wb',
        '  %bu.ri = bitcast float %bu.fr to i32',
        '  %bu.gi = bitcast float %bu.fg to i32',
        '  %bu.bi = bitcast float %bu.fb to i32',
        '  %bu.ri2 = add i32 %bu.ri, 65536',
        '  %bu.gi2 = add i32 %bu.gi, 65536',
        '  %bu.bi2 = add i32 %bu.bi, 131072',
        '  %bu.ro = bitcast i32 %bu.ri2 to float',
        '  %bu.go = bitcast i32 %bu.gi2 to float',
        '  %bu.bo = bitcast i32 %bu.bi2 to float',
        '  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 0, float %bu.ro)',
        '  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 1, float %bu.go)',
        '  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 2, float %bu.bo)',
        '  call void @dx.op.storeOutput.f32(i32 5, i32 0, i32 0, i8 3, float 0.000000e+00)',
        '  ret void',
    ]
    return ir[:start] + '\n'.join(L) + ir[end:]


# ---- 4. All 12 Tonemapping PS permutations -----------------------------------------------------------------

def _find_cb_handle(body: str, reg: int) -> str:
    m = re.findall(rf'(?m)^  (%\w+) = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 2, i32 \d+, i32 {reg}, i1 false\)', body)
    if len(m) != 1:
        raise ValueError(f'Expected 1 handle for cb{reg}, found {m}')
    return m[0]


def _find_tex_handle(body: str, reg: int) -> str:
    m = re.findall(rf'(?m)^  (%\w+) = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 0, i32 \d+, i32 {reg}, i1 false\)', body)
    if len(m) != 1:
        raise ValueError(f'Expected 1 handle for t{reg}, found {m}')
    return m[0]


def _find_samp_handle(body: str, reg: int) -> str:
    m = re.findall(rf'(?m)^  (%\w+) = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 3, i32 \d+, i32 {reg}, i1 false\)', body)
    if len(m) != 1:
        raise ValueError(f'Expected 1 handle for s{reg}, found {m}')
    return m[0]


def opt_tonemap(ir: str) -> str:
    if 't51' not in ir or 't4' not in ir or 'frem fast float' not in ir:
        raise ValueError('Not a tonemapping PS permutation')

    ir = name_ssa(ir)
    start, end = body_span(ir)
    body = ir[start:end]

    cb0 = _find_cb_handle(body, 0)
    cb6 = _find_cb_handle(body, 6)
    cb12 = _find_cb_handle(body, 12)
    t51 = _find_tex_handle(body, 51)
    s11 = _find_samp_handle(body, 11)

    # 1. Convert @dx.op.sample.f32 (i32 60, ..., float undef) -> @dx.op.sampleLevel.f32 (i32 62, ..., float 0.000000e+00)
    #    on 1-mip t0/t1 textures: avoids implicit quad derivatives and makes HAM2 early-exit 100% clean.
    body = re.sub(
        r'@dx\.op\.sample\.f32\(i32 60, ([^)]+), float undef\)',
        r'@dx.op.sampleLevel.f32(i32 62, \1, float 0.000000e+00)',
        body,
    )
    # Remove unused sample.f32 declaration if no calls remain
    ir_tail = ir[end:]
    if '@dx.op.sample.f32(' not in body:
        ir_tail = re.sub(r'(?m)^; Function Attrs:[^\n]*\ndeclare %dx\.types\.ResRet\.f32 @dx\.op\.sample\.f32\([^\n]+\n\n?', '', ir_tail)

    # 2. Identify SV_Position integer coords (%ix, %iy) and float coords (%fx, %fy, %fy_c = fy + 0.5)
    m_pos = re.search(
        r'(?m)^  (%\w+) = call float @dx\.op\.loadInput\.f32\(i32 4, i32 0, i32 0, i8 0, i32 undef\)\n'
        r'  (%\w+) = call float @dx\.op\.loadInput\.f32\(i32 4, i32 0, i32 0, i8 1, i32 undef\)\n'
        r'  (%\w+) = fptosi float \1 to i32\n'
        r'  (%\w+) = fptosi float \2 to i32\n'
        r'  (%\w+) = sitofp i32 \3 to float\n'
        r'  (%\w+) = sitofp i32 \4 to float',
        body,
    )
    if not m_pos:
        raise ValueError('Could not locate SV_Position int/float setup')
    svx, svy, ix, iy, fx, fy = m_pos.groups()

    # 3. Move vignette stereo-fold + coord math INSIDE `cb6[9].x > 0.0` AND replace float `frem` with integer fold.
    #    Match the exact 25-line vignette prelude + vignette body up to the merge label.
    vig_named_re = re.compile(
        r'(?m)^  (?P<c032>%\w+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' + re.escape(cb0) + r', i32 32\)\n'
        r'  (?P<st>%\w+) = extractvalue %dx\.types\.CBufRet\.i32 (?P=c032), 0\n'
        r'  (?P<st0>%\w+) = icmp eq i32 (?P=st), 0\n'
        r'  br i1 (?P=st0), label %(?P<ljoin>L\d+), label %(?P<lfold>L\d+)\n\n'
        r'(?P=lfold):[^\n]*\n'
        r'  (?P<shl>%\w+) = shl nsw i32 (?P<in_x>%\w+), 1\n'
        r'  (?P<shlf>%\w+) = sitofp i32 (?P=shl) to float\n'
        r'  (?P<c10a>%\w+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(cb6) + r', i32 10\)\n'
        r'  (?P<wa>%\w+) = extractvalue %dx\.types\.CBufRet\.f32 (?P=c10a), 0\n'
        r'  (?P<frem>%\w+) = frem fast float (?P=shlf), (?P=wa)\n'
        r'  (?P<fremi>%\w+) = fptosi float (?P=frem) to i32\n'
        r'  br label %(?P=ljoin)\n\n'
        r'(?P=ljoin):[^\n]*\n'
        r'  (?P<px_phi>%\w+) = phi i32 \[ (?P=fremi), %(?P=lfold) \], \[ (?P=in_x), %(?P<prev_blk>\w+) \]\n'
        r'  (?P<pxf>%\w+) = sitofp i32 (?P=px_phi) to float\n'
        r'  (?P<pxc>%\w+) = fadd fast float (?P=pxf), 5\.000000e-01\n'
        r'  (?P<c10b>%\w+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(cb6) + r', i32 10\)\n'
        r'  (?P<iw>%\w+) = extractvalue %dx\.types\.CBufRet\.f32 (?P=c10b), 2\n'
        r'  (?P<ih>%\w+) = extractvalue %dx\.types\.CBufRet\.f32 (?P=c10b), 3\n'
        r'  (?P<iw2>%\w+) = fmul fast float (?P=iw), 2\.000000e\+00\n'
        r'  (?P<nx0>%\w+) = fmul fast float (?P=iw2), (?P=pxc)\n'
        r'  (?P<yc2>%\w+) = fmul fast float (?P<fy_c>%\w+), 2\.000000e\+00\n'
        r'  (?P<ny0>%\w+) = fmul fast float (?P=yc2), (?P=ih)\n'
        r'  (?P<nx>%\w+) = fadd fast float (?P=nx0), -1\.000000e\+00\n'
        r'  (?P<ny>%\w+) = fadd fast float (?P=ny0), -1\.000000e\+00\n'
        r'  (?P<wb>%\w+) = extractvalue %dx\.types\.CBufRet\.f32 (?P=c10b), 0\n'
        r'  (?P<hb>%\w+) = extractvalue %dx\.types\.CBufRet\.f32 (?P=c10b), 1\n'
        r'  (?P<c14>%\w+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(cb6) + r', i32 14\)\n'
        r'  (?P<c14x>%\w+) = extractvalue %dx\.types\.CBufRet\.f32 (?P=c14), 0\n'
        r'  (?P<sx>%\w+) = fmul fast float (?P=c14x), (?P=wb)\n'
        r'  (?P<vx>%\w+) = fmul fast float (?P=sx), (?P=nx)\n'
        r'  (?P<sy>%\w+) = fmul fast float (?P=c14x), (?P=hb)\n'
        r'  (?P<vy>%\w+) = fmul fast float (?P=sy), (?P=ny)\n'
        r'  (?P<c9>%\w+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(cb6) + r', i32 9\)\n'
        r'  (?P<c9x>%\w+) = extractvalue %dx\.types\.CBufRet\.f32 (?P=c9), 0\n'
        r'  (?P<vig_on>%\w+) = fcmp fast ogt float (?P=c9x), 0\.000000e\+00\n'
        r'  br i1 (?P=vig_on), label %(?P<lvig>L\d+), label %(?P<lmerge>L\d+)\n\n'
        r'(?P=lvig):[^\n]*\n'
    )
    m_vig = vig_named_re.search(body)
    if not m_vig:
        raise ValueError('Named vignette prelude pattern did not match')

    g = m_vig.groupdict()
    # Notice: in %lmerge's phi nodes, `[ %col, %ljoin ]` must become `[ %col, %vig.check ]`!
    # We keep %ljoin as the block label of the vignette check itself so existing phi preds `[ %col, %ljoin ]` stay 100% valid!
    # Wait: %ljoin's predecessor is whatever block came right before %c032! That's `%prev_blk` (e.g. %entry or %L64).
    # So we simply emit `br label %ljoin\n\n%ljoin:` right where `%c032` started? Even simpler:
    # Replace the matched region with:
    #   %c9 = cb6[9]; %c9x = .x; %vig_on = ogt %c9x, 0.0; br i1 %vig_on, label %lvig, label %lmerge
    #   %lvig:
    #     (integer stereo fold + vignette coords defining %vx, %vy!)
    # And update `[ ..., %ljoin ]` -> `[ ..., %prev_blk ]` in `%lmerge`!
    # AND remember %c14 (cb6[14]) is reused later in the lift/gamma block! Reload it locally where used OR keep `%c14` right before `br i1 %vig_on`?
    # Loading `%c14` inside `%lmerge` (or right before lift/gamma) avoids loading it on the hot path if lift/gamma is off!
    # Let's replace any uses of `%c14` AFTER `%lvig` by reloading `cb6[14]` right before that use!
    vig_repl = '\n'.join([
        f'  {g["c9"]} = call {F_RET} @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {cb6}, i32 9)',
        f'  {g["c9x"]} = extractvalue {F_RET} {g["c9"]}, 0',
        f'  {g["vig_on"]} = fcmp fast ogt float {g["c9x"]}, 0.000000e+00',
        f'  br i1 {g["vig_on"]}, label %{g["lvig"]}, label %{g["lmerge"]}',
        '',
        f'{g["lvig"]}:',
        f'  {g["c032"]} = call {I_RET} @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {cb0}, i32 32)',
        f'  {g["st"]} = extractvalue {I_RET} {g["c032"]}, 0',
        f'  {g["st0"]} = icmp eq i32 {g["st"]}, 0',
        f'  {g["c10b"]} = call {F_RET} @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {cb6}, i32 10)',
        f'  {g["wb"]} = extractvalue {F_RET} {g["c10b"]}, 0',
        f'  {g["hb"]} = extractvalue {F_RET} {g["c10b"]}, 1',
        f'  {g["iw"]} = extractvalue {F_RET} {g["c10b"]}, 2',
        f'  {g["ih"]} = extractvalue {F_RET} {g["c10b"]}, 3',
        # Exact integer stereo fold: x2 = 2*x; folded = (x2 >= W_i) ? (x2 - W_i) : x2  (matches fmod(2*x, W) for 0 <= x < W)
        f'  %vig.wi = fptosi float {g["wb"]} to i32',
        f'  %vig.x2 = shl nsw i32 {g["in_x"]}, 1',
        '  %vig.ge = icmp sge i32 %vig.x2, %vig.wi',
        '  %vig.sub = sub nsw i32 %vig.x2, %vig.wi',
        '  %vig.xfold = select i1 %vig.ge, i32 %vig.sub, i32 %vig.x2',
        f'  {g["px_phi"]} = select i1 {g["st0"]}, i32 {g["in_x"]}, i32 %vig.xfold',
        f'  {g["pxf"]} = sitofp i32 {g["px_phi"]} to float',
        f'  {g["pxc"]} = fadd fast float {g["pxf"]}, 5.000000e-01',
        f'  {g["iw2"]} = fmul fast float {g["iw"]}, 2.000000e+00',
        f'  {g["nx0"]} = fmul fast float {g["iw2"]}, {g["pxc"]}',
        f'  {g["yc2"]} = fmul fast float {g["fy_c"]}, 2.000000e+00',
        f'  {g["ny0"]} = fmul fast float {g["yc2"]}, {g["ih"]}',
        f'  {g["nx"]} = fadd fast float {g["nx0"]}, -1.000000e+00',
        f'  {g["ny"]} = fadd fast float {g["ny0"]}, -1.000000e+00',
        f'  %vig.c14 = call {F_RET} @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {cb6}, i32 14)',
        f'  {g["c14x"]} = extractvalue {F_RET} %vig.c14, 0',
        f'  {g["sx"]} = fmul fast float {g["c14x"]}, {g["wb"]}',
        f'  {g["vx"]} = fmul fast float {g["sx"]}, {g["nx"]}',
        f'  {g["sy"]} = fmul fast float {g["c14x"]}, {g["hb"]}',
        f'  {g["vy"]} = fmul fast float {g["sy"]}, {g["ny"]}',
    ]) + '\n'

    body = body[:m_vig.start()] + vig_repl + body[m_vig.end():]
    # Update phi predecessors in %lmerge from %ljoin -> %prev_blk
    body = body.replace(f', %{g["ljoin"]} ]', f', %{g["prev_blk"]} ]')
    # Reload %c14 cleanly inside lift/gamma wherever `extractvalue %dx.types.CBufRet.f32 <c14>, 3` appears
    c14_name = g['c14']
    c14_use_idx = 0
    def repl_c14_extract(m):
        nonlocal c14_use_idx
        c14_use_idx += 1
        dst = m.group(1)
        return (
            f'  %lg.c14_{c14_use_idx} = call {F_RET} @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {cb6}, i32 14)\n'
            f'  {dst} = extractvalue {F_RET} %lg.c14_{c14_use_idx}, 3'
        )
    body = re.sub(
        rf'(?m)^  (%\w+) = extractvalue %dx\.types\.CBufRet\.f32 {re.escape(c14_name)}, 3$',
        repl_c14_extract,
        body,
    )
    if re.search(re.escape(c14_name) + r'\b', body):
        raise ValueError(f'Unexpected remaining use of {c14_name}')

    # 4. Optimize EVERY `t51 + 3D hash + 4-layer grain + lift/gamma + 3D LUT + luma-preserve` stage
    #    (1 stage in single-MRT shaders, 2 stages in dual-MRT shaders).
    #    Match from `cb12[139]` (t51 load) through the end of the luma-preserve multiply by cb6[1].z!
    stage_re = re.compile(
        r'(?m)^  (?P<c139>%\w+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(cb12) + r', i32 139\)\n'
        r'(?:  [^\n]+\n){4,6}'
        r'  (?P<t51r>%\w+) = call %dx\.types\.ResRet\.i32 @dx\.op\.textureLoad\.i32\(i32 66, %dx\.types\.Handle ' + re.escape(t51) + r', i32 0, i32 (?P<tx>%\w+), i32 (?P<ty>%\w+), i32 undef, i32 undef, i32 undef, i32 undef\)\n'
        r'  (?P<sval>%\w+) = extractvalue %dx\.types\.ResRet\.i32 (?P=t51r), 1\n'
        r'  (?P<s5>%\w+) = and i32 (?P=sval), 31\n'
        r'  (?P<smask>%\w+) = shl i32 1, (?P=s5)\n'
        r'(?P<grain_body>(?:  [^\n]+\n)+?)'
        r'  (?P<gr_r>%\w+) = fmul fast float %\w+, %\w+\n'
        r'  (?P<gr_g>%\w+) = fmul fast float %\w+, %\w+\n'
        r'  (?P<gr_b>%\w+) = fmul fast float %\w+, %\w+\n'
        r'  (?P<c14i>%\w+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' + re.escape(cb6) + r', i32 14\)\n'
        r'  (?P<lg_en>%\w+) = extractvalue %dx\.types\.CBufRet\.i32 (?P=c14i), 1\n'
        r'  (?P<lg_z>%\w+) = icmp eq i32 (?P=lg_en), 0\n'
        r'  br i1 (?P=lg_z), label %(?P<llut>L\d+), label %(?P<llg>L\d+)(?:, !dx\.controlflow\.hints !\d+)?\n\n'
        r'(?P<lg_blocks>(?:[^\n]*\n)+?)'
        r'(?P=llut):[^\n]*\n'
        r'  (?P<in_r>%\w+) = phi float \[ (?P=gr_r), %(?P<gr_pred>\w+) \], \[ (?P<lg_r>%\w+), %(?P<lg_blk>L\d+) \], \[ (?P=gr_r), %(?P=llg) \]\n'
        r'  (?P<in_g>%\w+) = phi float \[ (?P=gr_g), %(?P=gr_pred) \], \[ (?P<lg_g>%\w+), %(?P=lg_blk) \], \[ (?P=gr_g), %(?P=llg) \]\n'
        r'  (?P<in_b>%\w+) = phi float \[ (?P=gr_b), %(?P=gr_pred) \], \[ (?P<lg_b>%\w+), %(?P=lg_blk) \], \[ (?P=gr_b), %(?P=llg) \]\n'
        r'  (?P<lr>%\w+) = call float @dx\.op\.unary\.f32\(i32 23, float (?P=in_r)\)\n'
        r'  (?P<lg>%\w+) = call float @dx\.op\.unary\.f32\(i32 23, float (?P=in_g)\)\n'
        r'  (?P<lb>%\w+) = call float @dx\.op\.unary\.f32\(i32 23, float (?P=in_b)\)\n'
        r'  (?P<c6>%\w+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(cb6) + r', i32 6\)\n'
        r'  (?P<c6x>%\w+) = extractvalue %dx\.types\.CBufRet\.f32 (?P=c6), 0\n'
        r'  (?P<lrm>%\w+) = fmul fast float (?P=c6x), (?P=lr)\n'
        r'  (?P<lgm>%\w+) = fmul fast float (?P=c6x), (?P=lg)\n'
        r'  (?P<lbm>%\w+) = fmul fast float (?P=c6x), (?P=lb)\n'
        r'  (?P<c6y>%\w+) = extractvalue %dx\.types\.CBufRet\.f32 (?P=c6), 1\n'
        r'  (?P<lu>%\w+) = fadd fast float (?P=lrm), (?P=c6y)\n'
        r'  (?P<lv>%\w+) = fadd fast float (?P=lgm), (?P=c6y)\n'
        r'  (?P<lw>%\w+) = fadd fast float (?P=lbm), (?P=c6y)\n'
        r'(?P<lut_blocks>(?:[^\n]*\n)+?)'
        r'(?P<lluma>L\d+):[^\n]*\n'
        r'  (?P<lut_r>%\w+) = phi float \[ %\w+, %L\d+ \], \[ (?P=in_r), %L\d+ \]\n'
        r'  (?P<lut_g>%\w+) = phi float \[ %\w+, %L\d+ \], \[ (?P=in_g), %L\d+ \]\n'
        r'  (?P<lut_b>%\w+) = phi float \[ %\w+, %L\d+ \], \[ (?P=in_b), %L\d+ \]\n'
        r'  (?P<d_lut>%\w+) = call float @dx\.op\.dot3\.f32\(i32 55, float (?P=lut_r), float (?P=lut_g), float (?P=lut_b), float 0x3FCB367A00000000, float 0x3FE6E2EB20000000, float 0x3FB27BB300000000\)\n'
        r'  (?P<mr>%\w+) = fmul fast float (?P=d_lut), (?P=in_r)\n'
        r'  (?P<mg>%\w+) = fmul fast float (?P=d_lut), (?P=in_g)\n'
        r'  (?P<mb>%\w+) = fmul fast float (?P=d_lut), (?P=in_b)\n'
        r'  (?P<d_in>%\w+) = call float @dx\.op\.dot3\.f32\(i32 55, float (?P=in_r), float (?P=in_g), float (?P=in_b), float 0x3FCB367A00000000, float 0x3FE6E2EB20000000, float 0x3FB27BB300000000\)\n'
        r'  (?P<d_max>%\w+) = call float @dx\.op\.binary\.f32\(i32 35, float 0x3F1A36E2E0000000, float (?P=d_in)\)\n'
        r'  (?P<q_r>%\w+) = fdiv fast float (?P=mr), (?P=d_max)\n'
        r'  (?P<q_g>%\w+) = fdiv fast float (?P=mg), (?P=d_max)\n'
        r'  (?P<q_b>%\w+) = fdiv fast float (?P=mb), (?P=d_max)\n'
        r'  (?P<c1>%\w+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' + re.escape(cb6) + r', i32 1\)\n'
        r'  (?P<c1w>%\w+) = extractvalue %dx\.types\.CBufRet\.f32 (?P=c1), 3\n'
        r'  (?P<sr>%\w+) = fsub fast float (?P=q_r), (?P=lut_r)\n'
        r'  (?P<sg>%\w+) = fsub fast float (?P=q_g), (?P=lut_g)\n'
        r'  (?P<sb>%\w+) = fsub fast float (?P=q_b), (?P=lut_b)\n'
        r'  (?P<tr_>%\w+) = fmul fast float (?P=c1w), (?P=sr)\n'
        r'  (?P<tg_>%\w+) = fmul fast float (?P=c1w), (?P=sg)\n'
        r'  (?P<tb_>%\w+) = fmul fast float (?P=c1w), (?P=sb)\n'
        r'  (?P<out_r>%\w+) = fadd fast float (?P=tr_), (?P=lut_r)\n'
        r'  (?P<out_g>%\w+) = fadd fast float (?P=tg_), (?P=lut_g)\n'
        r'  (?P<out_b>%\w+) = fadd fast float (?P=tb_), (?P=lut_b)\n'
    )

    stages = list(stage_re.finditer(body))
    if not stages:
        raise ValueError('Could not match Tonemap grain+LUT+luma stage')

    # Rewrite stages from last to first so string indices stay valid!
    # Also find the 3 inputs to grain layer 0 (`%121, %122, %123` in 7ed610db) from grain_body.
    for s_idx in range(len(stages) - 1, -1, -1):
        m = stages[s_idx]
        gd = m.groupdict()
        p = f'tm{s_idx}'
        gbody = gd['grain_body']

        # Find the exposed RGB entering layer 0 of grain:
        #   %180 = fmul fast float %121, %177
        #   %181 = fmul fast float %122, %178
        #   %182 = fmul fast float %123, %179
        m_g0 = re.search(
            r'(?m)^  (%\w+) = fadd fast float %\w+, 1\.000000e\+00\n'
            r'  (%\w+) = fadd fast float %\w+, 1\.000000e\+00\n'
            r'  (%\w+) = fadd fast float %\w+, 1\.000000e\+00\n'
            r'  %\w+ = fmul fast float (%\w+), \1\n'
            r'  %\w+ = fmul fast float (%\w+), \2\n'
            r'  %\w+ = fmul fast float (%\w+), \3\n',
            gbody,
        )
        if not m_g0:
            raise ValueError(f'Stage {s_idx}: could not extract pre-grain RGB')
        pre_r, pre_g, pre_b = m_g0.group(4), m_g0.group(5), m_g0.group(6)

        # Find LUT texture rangeId for t4 (rangeId=3 on 7ed610db, rangeId=4 on c16c6205 with t67!)
        # In Dual-MRT stage 1, t4 handle was already created in stage 0, so search full body.
        m_t4 = re.search(
            r'call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 0, i32 (\d+), i32 4, i1 false\)',
            body,
        )
        if not m_t4:
            raise ValueError(f'Stage {s_idx}: could not find t4 rangeId')
        t4_range = m_t4.group(1)

        # In Dual-MRT stage 1, grain_body reuses %v141, %v142, %v144, %v145 from stage 0!
        # Replace those with self-contained local computations inside the grain_on block!
        # Detect if grain_body references external frac(fx*0.1031) / frac(fy*0.1030):
        gbody_clean = gbody
        if '0x3FBA64C300000000' not in gbody_clean:
            # Find the 4 external vars in dot3:
            m_d3 = re.search(
                r'call float @dx\.op\.dot3\.f32\(i32 55, float (%\w+), float (%\w+), float (%\w+), float (%\w+), float (%\w+), float (%\w+)\)',
                gbody_clean,
            )
            if not m_d3:
                raise ValueError(f'Stage {s_idx}: dual-MRT grain dot3 not found')
            ef1, ef2, _, ef4, ef5, _ = m_d3.groups()
            local_xy = '\n'.join([
                f'  %{p}.gx0 = fmul fast float {fx}, 0x3FBA64C300000000',
                f'  %{p}.gy0 = fmul fast float {fy}, 0x3FBA5E3540000000',
                f'  %{p}.gx1 = call float @dx.op.unary.f32(i32 22, float %{p}.gx0)',
                f'  %{p}.gy1 = call float @dx.op.unary.f32(i32 22, float %{p}.gy0)',
                f'  %{p}.gx2 = fadd fast float %{p}.gy1, 0x4040AA3D80000000',
                f'  %{p}.gy2 = fadd fast float %{p}.gx1, 0x4040AA3D80000000',
            ]) + '\n'
            for old_v, new_v in [(ef1, f'%{p}.gx1'), (ef2, f'%{p}.gy1'), (ef4, f'%{p}.gx2'), (ef5, f'%{p}.gy2')]:
                gbody_clean = re.sub(re.escape(old_v) + r'\b', new_v, gbody_clean)
            gbody_clean = local_xy + gbody_clean

        # Re-emit grain_body with unique local prefix so stage 0 and stage 1 never collide if needed,
        # actually their original %vN names are already unique! We only need to re-emit the 3 final fmul lines.
        m_last3 = re.search(
            r'(?m)(  ' + re.escape(gd['gr_r']) + r' = fmul fast float [^\n]+\n'
            r'  ' + re.escape(gd['gr_g']) + r' = fmul fast float [^\n]+\n'
            r'  ' + re.escape(gd['gr_b']) + r' = fmul fast float [^\n]+\n)',
            m.group(0),
        )
        last3_txt = m_last3.group(1)

        # Build the clean uniform-guarded stage:
        #   - Check cb6[13].xyzw OR == 0  -> grain_on (uniform scalar!)
        #   - Check cb6[12].x == -1       -> lut0_all (uniform scalar!)
        #   - Only load t51 if (grain_on || !lut0_all)!
        #   - Only run 3D hash + 4-layer grain if grain_on!
        #   - Keep original lift/gamma block (`cb6[14].y != 0`) intact (it's already uniform-guarded!)
        #   - In LUT block: if lut0_all -> direct t4 SampleLevel (zero mask checks, zero lerp(..., 1.0)!)
        #                   else -> t4 -> t5 -> t6 fallback using %smask (zero dead lerp(..., 1.0)!)
        #   - In luma-preserve: uniform guard `cb6[1].w != 0.0`, inside use 1x rcp instead of 3x fdiv!
        out = [
            f'  %{p}.c13 = call {I_RET} @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {cb6}, i32 13)',
            f'  %{p}.g0 = extractvalue {I_RET} %{p}.c13, 0',
            f'  %{p}.g1 = extractvalue {I_RET} %{p}.c13, 1',
            f'  %{p}.g2 = extractvalue {I_RET} %{p}.c13, 2',
            f'  %{p}.g3 = extractvalue {I_RET} %{p}.c13, 3',
            f'  %{p}.g01 = or i32 %{p}.g0, %{p}.g1',
            f'  %{p}.g23 = or i32 %{p}.g2, %{p}.g3',
            f'  %{p}.gall = or i32 %{p}.g01, %{p}.g23',
            f'  %{p}.grain_on = icmp ne i32 %{p}.gall, 0',
            f'  %{p}.c12 = call {I_RET} @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {cb6}, i32 12)',
            f'  %{p}.m0 = extractvalue {I_RET} %{p}.c12, 0',
            f'  %{p}.lut0_all = icmp eq i32 %{p}.m0, -1',
            f'  %{p}.not_all = xor i1 %{p}.lut0_all, true',
            f'  %{p}.need_t51 = or i1 %{p}.grain_on, %{p}.not_all',
            f'  br i1 %{p}.need_t51, label %{p}.ld_t51, label %{p}.after_grain',
            '',
            f'{p}.ld_t51:',
            f'  {gd["c139"]} = call {F_RET} @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {cb12}, i32 139)',
            f'  %{p}.s139x = extractvalue {F_RET} {gd["c139"]}, 0',
            f'  %{p}.s139y = extractvalue {F_RET} {gd["c139"]}, 1',
            f'  %{p}.sx = fmul fast float %{p}.s139x, {fx}',
            f'  %{p}.sy = fmul fast float %{p}.s139y, {fy}',
            f'  %{p}.ux = fptoui float %{p}.sx to i32',
            f'  %{p}.uy = fptoui float %{p}.sy to i32',
            f'  {gd["t51r"]} = call {RI_RET} @dx.op.textureLoad.i32(i32 66, %dx.types.Handle {t51}, i32 0, i32 %{p}.ux, i32 %{p}.uy, i32 undef, i32 undef, i32 undef, i32 undef)',
            f'  {gd["sval"]} = extractvalue {RI_RET} {gd["t51r"]}, 1',
            f'  {gd["s5"]} = and i32 {gd["sval"]}, 31',
            f'  %{p}.smask_ld = shl i32 1, {gd["s5"]}',
            f'  br i1 %{p}.grain_on, label %{p}.do_grain, label %{p}.after_grain',
            '',
            f'{p}.do_grain:',
        ]
        # Replace original %smask inside gbody_clean with %{p}.smask_ld
        gbody_patched = re.sub(re.escape(gd['smask']) + r'\b', f'%{p}.smask_ld', gbody_clean)
        last3_patched = re.sub(re.escape(gd['smask']) + r'\b', f'%{p}.smask_ld', last3_txt)
        out.append(gbody_patched.rstrip('\n'))
        out.append(last3_patched.rstrip('\n'))
        out += [
            f'  br label %{p}.after_grain',
            '',
            f'{p}.after_grain:',
            f'  %{p}.smask = phi i32 [ -1, %{gd["gr_pred"]} ], [ %{p}.smask_ld, %{p}.ld_t51 ], [ %{p}.smask_ld, %{p}.do_grain ]',
            f'  %{p}.gr = phi float [ {pre_r}, %{gd["gr_pred"]} ], [ {pre_r}, %{p}.ld_t51 ], [ {gd["gr_r"]}, %{p}.do_grain ]',
            f'  %{p}.gg = phi float [ {pre_g}, %{gd["gr_pred"]} ], [ {pre_g}, %{p}.ld_t51 ], [ {gd["gr_g"]}, %{p}.do_grain ]',
            f'  %{p}.gb = phi float [ {pre_b}, %{gd["gr_pred"]} ], [ {pre_b}, %{p}.ld_t51 ], [ {gd["gr_b"]}, %{p}.do_grain ]',
            f'  {gd["c14i"]} = call {I_RET} @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {cb6}, i32 14)',
            f'  {gd["lg_en"]} = extractvalue {I_RET} {gd["c14i"]}, 1',
            f'  {gd["lg_z"]} = icmp eq i32 {gd["lg_en"]}, 0',
            f'  br i1 {gd["lg_z"]}, label %{gd["llut"]}, label %{gd["llg"]}',
            '',
        ]
        # Patch lift/gamma block to read %{p}.gr/%{p}.gg/%{p}.gb instead of original gr_r/gr_g/gr_b
        lg_patched = gd['lg_blocks']
        for old_v, new_v in [(gd['gr_r'], f'%{p}.gr'), (gd['gr_g'], f'%{p}.gg'), (gd['gr_b'], f'%{p}.gb')]:
            lg_patched = re.sub(re.escape(old_v) + r'\b', new_v, lg_patched)
        out.append(lg_patched.rstrip('\n'))
        out += [
            '',
            f'{gd["llut"]}:',
            f'  {gd["in_r"]} = phi float [ %{p}.gr, %{p}.after_grain ], [ {gd["lg_r"]}, %{gd["lg_blk"]} ], [ %{p}.gr, %{gd["llg"]} ]',
            f'  {gd["in_g"]} = phi float [ %{p}.gg, %{p}.after_grain ], [ {gd["lg_g"]}, %{gd["lg_blk"]} ], [ %{p}.gg, %{gd["llg"]} ]',
            f'  {gd["in_b"]} = phi float [ %{p}.gb, %{p}.after_grain ], [ {gd["lg_b"]}, %{gd["lg_blk"]} ], [ %{p}.gb, %{gd["llg"]} ]',
            f'  {gd["lr"]} = call float @dx.op.unary.f32(i32 23, float {gd["in_r"]})',
            f'  {gd["lg"]} = call float @dx.op.unary.f32(i32 23, float {gd["in_g"]})',
            f'  {gd["lb"]} = call float @dx.op.unary.f32(i32 23, float {gd["in_b"]})',
            f'  {gd["c6"]} = call {F_RET} @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {cb6}, i32 6)',
            f'  {gd["c6x"]} = extractvalue {F_RET} {gd["c6"]}, 0',
            f'  {gd["lrm"]} = fmul fast float {gd["c6x"]}, {gd["lr"]}',
            f'  {gd["lgm"]} = fmul fast float {gd["c6x"]}, {gd["lg"]}',
            f'  {gd["lbm"]} = fmul fast float {gd["c6x"]}, {gd["lb"]}',
            f'  {gd["c6y"]} = extractvalue {F_RET} {gd["c6"]}, 1',
            f'  {gd["lu"]} = fadd fast float {gd["lrm"]}, {gd["c6y"]}',
            f'  {gd["lv"]} = fadd fast float {gd["lgm"]}, {gd["c6y"]}',
            f'  {gd["lw"]} = fadd fast float {gd["lbm"]}, {gd["c6y"]}',
            f'  %{p}.ht4 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 {t4_range}, i32 4, i1 false)',
            f'  %{p}.s4 = call {R_RET} @dx.op.sampleLevel.f32(i32 62, %dx.types.Handle %{p}.ht4, %dx.types.Handle {s11}, float {gd["lu"]}, float {gd["lv"]}, float {gd["lw"]}, float undef, i32 0, i32 0, i32 0, float 0.000000e+00)',
            f'  %{p}.r4 = extractvalue {R_RET} %{p}.s4, 0',
            f'  %{p}.g4 = extractvalue {R_RET} %{p}.s4, 1',
            f'  %{p}.b4 = extractvalue {R_RET} %{p}.s4, 2',
            # Uniform fast bypass: if cb6[12].x == -1, LUT 0 ALWAYS hits for every stencil bit!
            f'  br i1 %{p}.lut0_all, label %{gd["lluma"]}, label %{p}.lut_chk0',
            '',
            f'{p}.lut_chk0:',
            f'  %{p}.k0 = and i32 %{p}.m0, %{p}.smask',
            f'  %{p}.h0 = icmp ne i32 %{p}.k0, 0',
            f'  br i1 %{p}.h0, label %{gd["lluma"]}, label %{p}.lut1',
            '',
            f'{p}.lut1:',
            f'  %{p}.ht5 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 {t4_range}, i32 5, i1 false)',
            f'  %{p}.s5 = call {R_RET} @dx.op.sampleLevel.f32(i32 62, %dx.types.Handle %{p}.ht5, %dx.types.Handle {s11}, float {gd["lu"]}, float {gd["lv"]}, float {gd["lw"]}, float undef, i32 0, i32 0, i32 0, float 0.000000e+00)',
            f'  %{p}.r5 = extractvalue {R_RET} %{p}.s5, 0',
            f'  %{p}.g5 = extractvalue {R_RET} %{p}.s5, 1',
            f'  %{p}.b5 = extractvalue {R_RET} %{p}.s5, 2',
            f'  %{p}.m1 = extractvalue {I_RET} %{p}.c12, 1',
            f'  %{p}.k1 = and i32 %{p}.m1, %{p}.smask',
            f'  %{p}.h1 = icmp ne i32 %{p}.k1, 0',
            f'  br i1 %{p}.h1, label %{gd["lluma"]}, label %{p}.lut2',
            '',
            f'{p}.lut2:',
            f'  %{p}.ht6 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 {t4_range}, i32 6, i1 false)',
            f'  %{p}.s6 = call {R_RET} @dx.op.sampleLevel.f32(i32 62, %dx.types.Handle %{p}.ht6, %dx.types.Handle {s11}, float {gd["lu"]}, float {gd["lv"]}, float {gd["lw"]}, float undef, i32 0, i32 0, i32 0, float 0.000000e+00)',
            f'  %{p}.r6 = extractvalue {R_RET} %{p}.s6, 0',
            f'  %{p}.g6 = extractvalue {R_RET} %{p}.s6, 1',
            f'  %{p}.b6 = extractvalue {R_RET} %{p}.s6, 2',
            f'  %{p}.m2 = extractvalue {I_RET} %{p}.c12, 2',
            f'  %{p}.k2 = and i32 %{p}.m2, %{p}.smask',
            f'  %{p}.h2 = icmp ne i32 %{p}.k2, 0',
            f'  %{p}.r2f = select i1 %{p}.h2, float %{p}.r6, float {gd["in_r"]}',
            f'  %{p}.g2f = select i1 %{p}.h2, float %{p}.g6, float {gd["in_g"]}',
            f'  %{p}.b2f = select i1 %{p}.h2, float %{p}.b6, float {gd["in_b"]}',
            f'  br label %{gd["lluma"]}',
            '',
            f'{gd["lluma"]}:',
            f'  {gd["lut_r"]} = phi float [ %{p}.r4, %{gd["llut"]} ], [ %{p}.r4, %{p}.lut_chk0 ], [ %{p}.r5, %{p}.lut1 ], [ %{p}.r2f, %{p}.lut2 ]',
            f'  {gd["lut_g"]} = phi float [ %{p}.g4, %{gd["llut"]} ], [ %{p}.g4, %{p}.lut_chk0 ], [ %{p}.g5, %{p}.lut1 ], [ %{p}.g2f, %{p}.lut2 ]',
            f'  {gd["lut_b"]} = phi float [ %{p}.b4, %{gd["llut"]} ], [ %{p}.b4, %{p}.lut_chk0 ], [ %{p}.b5, %{p}.lut1 ], [ %{p}.b2f, %{p}.lut2 ]',
            # Uniform guard on luma-preserve blend (cb6[1].w != 0.0); inside use 1x rcp instead of 3x fdiv!
            f'  {gd["c1"]} = call {F_RET} @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {cb6}, i32 1)',
            f'  {gd["c1w"]} = extractvalue {F_RET} {gd["c1"]}, 3',
            f'  %{p}.lp_on = fcmp fast one float {gd["c1w"]}, 0.000000e+00',
            f'  br i1 %{p}.lp_on, label %{p}.lp_do, label %{p}.lp_join',
            '',
            f'{p}.lp_do:',
            f'  {gd["d_lut"]} = call float @dx.op.dot3.f32(i32 55, float {gd["lut_r"]}, float {gd["lut_g"]}, float {gd["lut_b"]}, float 0x3FCB367A00000000, float 0x3FE6E2EB20000000, float 0x3FB27BB300000000)',
            f'  {gd["d_in"]} = call float @dx.op.dot3.f32(i32 55, float {gd["in_r"]}, float {gd["in_g"]}, float {gd["in_b"]}, float 0x3FCB367A00000000, float 0x3FE6E2EB20000000, float 0x3FB27BB300000000)',
            f'  {gd["d_max"]} = call float @dx.op.binary.f32(i32 35, float 0x3F1A36E2E0000000, float {gd["d_in"]})',
            f'  %{p}.inv = fdiv fast float 1.000000e+00, {gd["d_max"]}',
            f'  %{p}.rat = fmul fast float {gd["d_lut"]}, %{p}.inv',
            f'  {gd["q_r"]} = fmul fast float {gd["in_r"]}, %{p}.rat',
            f'  {gd["q_g"]} = fmul fast float {gd["in_g"]}, %{p}.rat',
            f'  {gd["q_b"]} = fmul fast float {gd["in_b"]}, %{p}.rat',
            f'  {gd["sr"]} = fsub fast float {gd["q_r"]}, {gd["lut_r"]}',
            f'  {gd["sg"]} = fsub fast float {gd["q_g"]}, {gd["lut_g"]}',
            f'  {gd["sb"]} = fsub fast float {gd["q_b"]}, {gd["lut_b"]}',
            f'  {gd["tr_"]} = fmul fast float {gd["c1w"]}, {gd["sr"]}',
            f'  {gd["tg_"]} = fmul fast float {gd["c1w"]}, {gd["sg"]}',
            f'  {gd["tb_"]} = fmul fast float {gd["c1w"]}, {gd["sb"]}',
            f'  %{p}.lr = fadd fast float {gd["tr_"]}, {gd["lut_r"]}',
            f'  %{p}.lg = fadd fast float {gd["tg_"]}, {gd["lut_g"]}',
            f'  %{p}.lb = fadd fast float {gd["tb_"]}, {gd["lut_b"]}',
            f'  br label %{p}.lp_join',
            '',
            f'{p}.lp_join:',
            f'  {gd["out_r"]} = phi float [ {gd["lut_r"]}, %{gd["lluma"]} ], [ %{p}.lr, %{p}.lp_do ]',
            f'  {gd["out_g"]} = phi float [ {gd["lut_g"]}, %{gd["lluma"]} ], [ %{p}.lg, %{p}.lp_do ]',
            f'  {gd["out_b"]} = phi float [ {gd["lut_b"]}, %{gd["lluma"]} ], [ %{p}.lb, %{p}.lp_do ]',
        ]
        # Note: in stage 1 of Dual-MRT, `gr_pred` in original phi was stage 0's `lluma` block!
        # Since stage 0 now ends in `tm0.lp_join` (NOT `lluma`!), if s_idx == 1, its predecessor block is `tm0.lp_join`!
        pred_blk = 'tm0.lp_join' if s_idx == 1 else gd['gr_pred']
        out_txt = '\n'.join(out).replace(f', %{gd["gr_pred"]} ]', f', %{pred_blk} ]') + '\n'
        body = body[:m.start()] + out_txt + body[m.end():]

    return ir[:start] + body + ir_tail


def build_one(key: int, original: bytes) -> bytes:
    if ham.fnv1a(original) != key:
        raise ValueError(f'Hash mismatch: expected {key:016x}, got {ham.fnv1a(original):016x}')
    with tempfile.TemporaryDirectory() as td:
        work = Path(td)
        ir = ham.disassemble(original, work)
        if key == BLOOM_DOWN_MIP1:
            opt_ir = opt_bloom_down(ir, is_mip1=True)
        elif key == BLOOM_DOWN_REST:
            opt_ir = opt_bloom_down(ir, is_mip1=False)
        elif key == BLOOM_UP:
            opt_ir = opt_bloom_up(ir)
        elif key in TONEMAP_KEYS:
            opt_ir = opt_tonemap(ir)
        else:
            raise ValueError(f'Unsupported shader key {key:016x}')
        container = ham.assemble(opt_ir, work)
    if dc.dxil_hash(container) != container[4:20]:
        raise RuntimeError(f'DXIL validator output hash mismatch for {key:016x}')
    return container


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--shaders', type=Path, required=True, help='Extracted 2.51 static shaders directory')
    parser.add_argument('--out', type=Path, required=True, help='Output folder (src/Shaders/stereo_bloom)')
    args = parser.parse_args()

    keys = [BLOOM_DOWN_MIP1, BLOOM_DOWN_REST, BLOOM_UP] + TONEMAP_KEYS
    args.out.mkdir(parents=True, exist_ok=True)
    ok = failed = 0
    for key in keys:
        src = args.shaders / f'{key:016x}.dxil'
        if not src.exists():
            print(f'MISS {key:016x}.dxil')
            failed += 1
            continue
        try:
            orig = src.read_bytes()
            patched = build_one(key, orig)
            (args.out / f'{key:016x}.dxil').write_bytes(patched)
            print(f'OK   {key:016x}: {len(orig):5d} -> {len(patched):5d} bytes')
            ok += 1
        except Exception as exc:
            print(f'FAIL {key:016x}: {exc}')
            failed += 1
    print(f'Built {ok}/{len(keys)}, failed {failed}')
    return 1 if failed else 0


if __name__ == '__main__':
    sys.exit(main())
