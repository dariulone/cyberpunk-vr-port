"""Layer sky early-out and eye-tracked foveated cone counts onto DrawConeAO (5/10/15-cone twins, both asym_ao and asym_ao_es).

Reads live parameters from cb3[15] (bytes 240..255, inside the same 256B D3D12 CBV page,
untouched by both the cone trace and the temporal shader):
  cb3[15].x : packed left/mono gaze UV  (u_u16 | (v_u16 << 16)), 0..65535 -> [0, 1]
  cb3[15].y : packed right gaze UV      (u_u16 | (v_u16 << 16)), 0..65535 -> [0, 1]
  cb3[15].z : packed radial thresholds  (r_in_u16 | (r_out_u16 << 16)), 0..65535 -> [0, 1]
  cb3[15].w : (0x46414F00 | mode)
              mode 0 = off (original cones everywhere, no sky skip)
              mode 1 = sky early-out only (skip (t1 & 31) == 16 before cone loop)
              mode 2 = sky early-out + balanced foveated cones (15->7/4, 10->5/3, 5->3/2)
              mode 3 = sky early-out + aggressive foveated cones (15->5/3, 10->4/2, 5->2/2)

Without the 0x46414F00 tag in cb3[15].w, mode defaults to 0 (identical to shipped asym_ao / asym_ao_es).
"""
import argparse
import math
import re
import struct
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / 'hidden_area_tests'))
import ham_shaders as ham  # noqa: E402
import dxil_container as dc  # noqa: E402

TAG_HI24 = 0x46414F00  # "FAO\0"

# Per-quality DrawConeAO cone schedules: orig_cones -> (samples_per_cone, mode2=(mid,out), mode3=(mid,out))
CONE_PROFILES = {
    15: (10, (7, 4), (5, 3)),  # High
    10: (6,  (5, 3), (4, 2)),  # Medium
    5:  (3,  (3, 2), (2, 2)),  # Low
}


def flt(v: float) -> str:
    v, = struct.unpack('<f', struct.pack('<f', v))
    return '0x%016X' % struct.unpack('>Q', struct.pack('>d', v))[0]


def s32(v: int) -> int:
    return v if v < 0x80000000 else v - 0x100000000


def replace_exact(text: str, old: str, new: str, count: int = 1) -> str:
    found = text.count(old)
    if found != count:
        raise ValueError(f'Expected {count} occurrence(s), found {found} for: {old!r}')
    return text.replace(old, new)


def patch_ir(ir: str) -> str:
    if '%fov.r15' in ir:
        raise ValueError('IR already has foveated AO patch')

    has_merge = '%asym.mg.ms = phi' in ir

    # Auto-detect cone count (5 / 10 / 15), loop backedge, exit block, and optional ao_merge sample count.
    m_cmp = re.search(
        r'(?m)^  (%\d+) = icmp eq i32 (%\d+), (5|10|15)\n'
        r'((?:  %asym\.mg\.[^\n]+\n)*)'
        r'  br i1 \1, label %(\d+), label %(\d+)$',
        ir,
    )
    if not m_cmp:
        raise ValueError('Could not locate DrawConeAO cone loop compare (5/10/15)')
    cmp_reg, cnt_reg, cones_s, _mg_block, exit_lbl, hdr_lbl = m_cmp.groups()
    orig_cones = int(cones_s)
    samples_per_cone, (m2_mid, m2_out), (m3_mid, m3_out) = CONE_PROFILES[orig_cones]

    # Exact 2*pi/N literal used in loop header `%258 = fmul fast float %256, <dphi_lit>`.
    mg_phi_pat = r'  %asym\.mg\.ms = phi i32 \[ 0, %\2 \], \[ (%asym\.mg\.ms\d+), %\1 \]\n' if has_merge else r'()'
    m_hdr = re.search(
        rf'; <label>:{hdr_lbl}[^\n]*; preds = %(\d+), %(\d+)\n'
        r'  %\d+ = phi float \[ 0\.000000e\+00, %\2 \], \[ (%\d+), %\1 \]\n'
        r'  %\d+ = phi float \[ 0\.000000e\+00, %\2 \], \[ (%\d+), %\1 \]\n'
        r'  %\d+ = phi float \[ 0\.000000e\+00, %\2 \], \[ (%\d+), %\1 \]\n'
        r'  %\d+ = phi float \[ 0\.000000e\+00, %\2 \], \[ (%\d+), %\1 \]\n'
        r'  %\d+ = phi float \[ 5\.000000e-01, %\2 \], \[ %\d+, %\1 \]\n'
        r'  %\d+ = phi i32 \[ 0, %\2 \], \[ %\d+, %\1 \]\n'
        + mg_phi_pat
        + r'  %\d+ = fmul fast float %\d+, (0x[0-9A-Fa-f]+)\n',
        ir,
    )
    if not m_hdr:
        raise ValueError(f'Could not locate cone loop header %{hdr_lbl} phis / 2pi/N literal (has_merge={has_merge})')
    back_lbl, pre_lbl, ao_reg, bnx_reg, bny_reg, bnz_reg, mg_ms_reg, orig_dphi = m_hdr.groups()

    # Locate t1 material load (`%174` in 2.5, `%177` in 2.51).
    m_t1 = re.search(
        r'(?m)^  (%\d+) = call %dx\.types\.ResRet\.i32 @dx\.op\.textureLoad\.i32\([^\n]+\n'
        r'  (%\d+) = extractvalue %dx\.types\.ResRet\.i32 \1, 0$',
        ir,
    )
    if not m_t1:
        raise ValueError('Could not find t1 material textureLoad.i32')
    t1_val = m_t1.group(2)

    # 1. Grow cb3 metadata size 236 -> 256 so row 15 (bytes 240..255) is in-bounds for DXIL validator.
    ir = replace_exact(
        ir,
        '%hostlayout.CustomConstantBuffer = type { <4 x float>, <4 x float>, <4 x float>, float, i32, <2 x i32>, [4 x <4 x float>], [4 x <4 x float>], <4 x float>, <4 x float>, float, i32, i32 }',
        '%hostlayout.CustomConstantBuffer = type { <4 x float>, <4 x float>, <4 x float>, float, i32, <2 x i32>, [4 x <4 x float>], [4 x <4 x float>], <4 x float>, <4 x float>, float, i32, i32, <4 x i32> }',
    )
    ir = replace_exact(
        ir,
        '!{i32 0, %hostlayout.CustomConstantBuffer* undef, !"", i32 0, i32 3, i32 1, i32 236, null}',
        '!{i32 0, %hostlayout.CustomConstantBuffer* undef, !"", i32 0, i32 3, i32 1, i32 256, null}',
    )

    # 2. Replace all 3 occurrences of 2*pi/N (jitter, azimuth step, sector solid-angle weight) with %fov.dphi
    #    BEFORE emitting prelude (which itself references orig_dphi).
    ir = replace_exact(ir, orig_dphi, '%fov.dphi', count=3)

    # 3. Emit cb3[15] decode + per-eye radial foveation tier right after `%10 = extractvalue ... %9, 2` in entry block.
    anchor_entry = '  %10 = extractvalue %dx.types.CBufRet.f32 %9, 2\n'
    inv_u16 = flt(1.0 / 65535.0)
    dp_orig = orig_dphi
    dp_m2_mid = flt(2.0 * math.pi / m2_mid)
    dp_m2_out = flt(2.0 * math.pi / m2_out)
    dp_m3_mid = flt(2.0 * math.pi / m3_mid)
    dp_m3_out = flt(2.0 * math.pi / m3_out)
    inv_2pi_k = flt(1.0 / (2.0 * math.pi * samples_per_cone))
    prelude = '\n'.join([
        '  %fov.r15 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle %5, i32 15)',
        '  %fov.gL = extractvalue %dx.types.CBufRet.i32 %fov.r15, 0',
        '  %fov.gR = extractvalue %dx.types.CBufRet.i32 %fov.r15, 1',
        '  %fov.rad = extractvalue %dx.types.CBufRet.i32 %fov.r15, 2',
        '  %fov.ctl = extractvalue %dx.types.CBufRet.i32 %fov.r15, 3',
        '  %fov.tag = and i32 %fov.ctl, -256',
        f'  %fov.tag_ok = icmp eq i32 %fov.tag, {s32(TAG_HI24)}',
        '  %fov.raw_mode = and i32 %fov.ctl, 255',
        '  %fov.mode = select i1 %fov.tag_ok, i32 %fov.raw_mode, i32 0',
        '  %fov.h_px = extractvalue %dx.types.CBufRet.f32 %9, 3',
        '  %fov.eye_w0 = select i1 %asym.ao.on, float %asym.ao.hw, float %asym.ao.wd',
        '  %fov.eye_w = call float @dx.op.binary.f32(i32 35, float %fov.eye_w0, float 1.000000e+00)  ; FMax(a,b)',
        '  %fov.h_safe = call float @dx.op.binary.f32(i32 35, float %fov.h_px, float 1.000000e+00)  ; FMax(a,b)',
        '  %fov.x_right = fsub fast float %asym.ao.tidc, %asym.ao.hw',
        '  %fov.is_right = xor i1 %asym.ao.left, true',
        '  %fov.use_right = and i1 %asym.ao.on, %fov.is_right',
        '  %fov.eye_x = select i1 %fov.use_right, float %fov.x_right, float %asym.ao.tidc',
        '  %fov.u = fdiv fast float %fov.eye_x, %fov.eye_w',
        '  %fov.yf = uitofp i32 %7 to float',
        '  %fov.yc = fadd fast float %fov.yf, 5.000000e-01',
        '  %fov.v = fdiv fast float %fov.yc, %fov.h_safe',
        '  %fov.gp = select i1 %fov.use_right, i32 %fov.gR, i32 %fov.gL',
        '  %fov.gxi = and i32 %fov.gp, 65535',
        '  %fov.gyi = lshr i32 %fov.gp, 16',
        '  %fov.gxf = uitofp i32 %fov.gxi to float',
        '  %fov.gyf = uitofp i32 %fov.gyi to float',
        f'  %fov.gu = fmul fast float %fov.gxf, {inv_u16}',
        f'  %fov.gv = fmul fast float %fov.gyf, {inv_u16}',
        '  %fov.r0i = and i32 %fov.rad, 65535',
        '  %fov.r1i = lshr i32 %fov.rad, 16',
        '  %fov.r0f = uitofp i32 %fov.r0i to float',
        '  %fov.r1f = uitofp i32 %fov.r1i to float',
        f'  %fov.rin = fmul fast float %fov.r0f, {inv_u16}',
        f'  %fov.rout = fmul fast float %fov.r1f, {inv_u16}',
        '  %fov.rin2 = fmul fast float %fov.rin, %fov.rin',
        '  %fov.rout2 = fmul fast float %fov.rout, %fov.rout',
        '  %fov.du = fsub fast float %fov.u, %fov.gu',
        '  %fov.dv = fsub fast float %fov.v, %fov.gv',
        '  %fov.du2 = fmul fast float %fov.du, %fov.du',
        '  %fov.dv2 = fmul fast float %fov.dv, %fov.dv',
        '  %fov.d2 = fadd fast float %fov.du2, %fov.dv2',
        '  %fov.mid = fcmp fast ogt float %fov.d2, %fov.rin2',
        '  %fov.out = fcmp fast ogt float %fov.d2, %fov.rout2',
        '  %fov.m2 = icmp eq i32 %fov.mode, 2',
        '  %fov.m3 = icmp sge i32 %fov.mode, 3',
        f'  %fov.n2a = select i1 %fov.mid, i32 {m2_mid}, i32 {orig_cones}',
        f'  %fov.n2 = select i1 %fov.out, i32 {m2_out}, i32 %fov.n2a',
        f'  %fov.dp2a = select i1 %fov.mid, float {dp_m2_mid}, float {dp_orig}',
        f'  %fov.dp2 = select i1 %fov.out, float {dp_m2_out}, float %fov.dp2a',
        f'  %fov.n3a = select i1 %fov.mid, i32 {m3_mid}, i32 {orig_cones}',
        f'  %fov.n3 = select i1 %fov.out, i32 {m3_out}, i32 %fov.n3a',
        f'  %fov.dp3a = select i1 %fov.mid, float {dp_m3_mid}, float {dp_orig}',
        f'  %fov.dp3 = select i1 %fov.out, float {dp_m3_out}, float %fov.dp3a',
        f'  %fov.na = select i1 %fov.m2, i32 %fov.n2, i32 {orig_cones}',
        '  %fov.n = select i1 %fov.m3, i32 %fov.n3, i32 %fov.na',
        f'  %fov.dpa = select i1 %fov.m2, float %fov.dp2, float {dp_orig}',
        '  %fov.dphi = select i1 %fov.m3, float %fov.dp3, float %fov.dpa',
    ] + ([f'  %fov.inv_kn = fmul fast float %fov.dphi, {inv_2pi_k}'] if has_merge else [])) + '\n'
    ir = replace_exact(ir, anchor_entry, anchor_entry + prelude)

    # 4. Replace fixed loop trip count N with %fov.n.
    ir = replace_exact(ir, f'  {cmp_reg} = icmp eq i32 {cnt_reg}, {orig_cones}\n', f'  {cmp_reg} = icmp eq i32 {cnt_reg}, %fov.n\n')

    # 5. Sky early-out at the end of preheader %{pre_lbl} (right before entering cone loop %{hdr_lbl}) when mode >= 1.
    m_pre = re.search(
        rf'(?m)^(  %\d+ = fmul fast float %\d+, 0x[0-9A-Fa-f]+\n)  br label %{hdr_lbl}\n',
        ir,
    )
    if not m_pre:
        raise ValueError(f'Could not locate preheader step scale -> br label %{hdr_lbl}')
    ir = replace_exact(
        ir,
        m_pre.group(0),
        m_pre.group(1)
        + '  %fov.sky_on = icmp sge i32 %fov.mode, 1\n'
        + f'  %fov.sky_bits = and i32 {t1_val}, 31\n'
        + '  %fov.is_noao = icmp eq i32 %fov.sky_bits, 16\n'
        + '  %fov.is_sky17 = icmp eq i32 %fov.sky_bits, 17\n'
        + '  %fov.is_sky = or i1 %fov.is_noao, %fov.is_sky17\n'
        + '  %fov.skip_sky = and i1 %fov.sky_on, %fov.is_sky\n'
        + f'  br i1 %fov.skip_sky, label %{exit_lbl}, label %{hdr_lbl}\n',
    )

    # 6. Merge sky-skip and loop-exit values cleanly at %{exit_lbl} so ao_merge & u0 store stay intact.
    two_pi = flt(2.0 * math.pi)
    m_post = re.search(
        rf'(?m)^; <label>:{exit_lbl}[^\n]*; preds = %{back_lbl}\n'
        rf'  (%\d+) = call float @dx\.op\.dot3\.f32\(i32 55, float {re.escape(bnx_reg)}, float {re.escape(bny_reg)}, float {re.escape(bnz_reg)}, float {re.escape(bnx_reg)}, float {re.escape(bny_reg)}, float {re.escape(bnz_reg)}\)[^\n]*\n'
        r'  (%\d+) = call float @dx\.op\.unary\.f32\(i32 25, float \1\)[^\n]*\n'
        rf'  (%\d+) = fmul fast float \2, {re.escape(bnx_reg)}\n'
        rf'  (%\d+) = fmul fast float \2, {re.escape(bny_reg)}\n'
        rf'  (%\d+) = fmul fast float \2, {re.escape(bnz_reg)}\n',
        ir,
    )
    if not m_post:
        raise ValueError(f'Could not locate exit block %{exit_lbl} dot3/rsqrt')
    r_dot, r_rsq, r_nx, r_ny, r_nz = m_post.groups()
    post_new = (
        f'; <label>:{exit_lbl}                                     ; preds = %{back_lbl}, %{pre_lbl}\n'
        f'  %fov.ao_sum = phi float [ {ao_reg}, %{back_lbl} ], [ {two_pi}, %{pre_lbl} ]\n'
        f'  %fov.bn_x = phi float [ {bnx_reg}, %{back_lbl} ], [ 0.000000e+00, %{pre_lbl} ]\n'
        f'  %fov.bn_y = phi float [ {bny_reg}, %{back_lbl} ], [ 0.000000e+00, %{pre_lbl} ]\n'
        f'  %fov.bn_z = phi float [ {bnz_reg}, %{back_lbl} ], [ 1.000000e+00, %{pre_lbl} ]\n'
        + (f'  %fov.mg_ms = phi i32 [ {mg_ms_reg}, %{back_lbl} ], [ 0, %{pre_lbl} ]\n' if has_merge else '')
        + f'  {r_dot} = call float @dx.op.dot3.f32(i32 55, float %fov.bn_x, float %fov.bn_y, float %fov.bn_z, float %fov.bn_x, float %fov.bn_y, float %fov.bn_z)  ; Dot3(ax,ay,az,bx,by,bz)\n'
        f'  {r_rsq} = call float @dx.op.unary.f32(i32 25, float {r_dot})  ; Rsqrt(value)\n'
        f'  {r_nx} = fmul fast float {r_rsq}, %fov.bn_x\n'
        f'  {r_ny} = fmul fast float {r_rsq}, %fov.bn_y\n'
        f'  {r_nz} = fmul fast float {r_rsq}, %fov.bn_z\n'
    )
    ir = replace_exact(ir, m_post.group(0), post_new)

    m_ao_norm = re.search(rf'(?m)^  (%\d+) = fmul fast float {re.escape(ao_reg)}, 0x3FC45F3060000000\n', ir)
    if not m_ao_norm:
        raise ValueError(f'Could not locate final AO normalization for {ao_reg}')
    ir = replace_exact(
        ir,
        m_ao_norm.group(0),
        f'  {m_ao_norm.group(1)} = fmul fast float %fov.ao_sum, 0x3FC45F3060000000\n',
    )

    if has_merge:
        m_lost = re.search(
            rf'(?m)^  %asym\.mg\.lostf = uitofp i32 {re.escape(mg_ms_reg)} to float\n'
            r'  %asym\.mg\.lost = fmul fast float %asym\.mg\.lostf, 0x[0-9A-Fa-f]+\n',
            ir,
        )
        if not m_lost:
            raise ValueError(f'Could not locate ao_merge lost-sample scale for {mg_ms_reg}')
        ir = replace_exact(
            ir,
            m_lost.group(0),
            '  %asym.mg.lostf = uitofp i32 %fov.mg_ms to float\n'
            '  %asym.mg.lost = fmul fast float %asym.mg.lostf, %fov.inv_kn\n',
        )
    return ir


def build_dxil(source: bytes) -> bytes:
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        ir = ham.disassemble(source, work)
        patched_ir = patch_ir(ir)
        container = ham.assemble(patched_ir, work)
    if dc.dxil_hash(container) != container[4:20]:
        raise RuntimeError('DXIL validator hash mismatch')
    return container


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--in', dest='src', type=Path, required=True, help='Input asym_ao or asym_ao_es .dxil')
    p.add_argument('--out', type=Path, required=True, help='Output signed DXIL path')
    args = p.parse_args()
    original = args.src.read_bytes()
    out_bytes = build_dxil(original)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_bytes(out_bytes)
    print(f'OK: {args.src.name} -> {args.out} ({len(original)} -> {len(out_bytes)} bytes, DXIL validated & signed)')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
