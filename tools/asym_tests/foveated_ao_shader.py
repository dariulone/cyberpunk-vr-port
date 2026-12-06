"""Layer sky early-out and eye-tracked foveated cone counts onto DrawConeAO (33f28d9a0e7a8352).

Reads live parameters from cb3[15] (bytes 240..255, inside the same 256B D3D12 CBV page,
untouched by both the cone trace and the temporal shader 059246fd5e64ea98):
  cb3[15].x : packed left/mono gaze UV  (u_u16 | (v_u16 << 16)), 0..65535 -> [0, 1]
  cb3[15].y : packed right gaze UV      (u_u16 | (v_u16 << 16)), 0..65535 -> [0, 1]
  cb3[15].z : packed radial thresholds  (r_in_u16 | (r_out_u16 << 16)), 0..65535 -> [0, 1]
  cb3[15].w : (0x46414F00 | mode)
              mode 0 = off (original 10 cones everywhere, no sky skip)
              mode 1 = sky early-out only (skip (t1 & 31) == 16 before cone loop)
              mode 2 = sky early-out + balanced foveated cones (10 / 5 / 3)
              mode 3 = sky early-out + aggressive foveated cones (10 / 4 / 2)

Without the 0x46414F00 tag in cb3[15].w, mode defaults to 0 (identical to shipped asym_ao).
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

TWO_PI_OVER_10 = '0x3FE41B2F80000000'
TAG_HI24 = 0x46414F00  # "FAO\0"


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

    # 2. Replace all 3 occurrences of 2*pi/10 (jitter, azimuth step, sector solid-angle weight) with %fov.dphi
    #    BEFORE emitting prelude (which itself references TWO_PI_OVER_10).
    ir = replace_exact(ir, TWO_PI_OVER_10, '%fov.dphi', count=3)

    # 3. Emit cb3[15] decode + per-eye radial foveation tier right after `%10 = extractvalue ... %9, 2` in entry block.
    anchor_entry = '  %10 = extractvalue %dx.types.CBufRet.f32 %9, 2\n'
    inv_u16 = flt(1.0 / 65535.0)
    dp10 = TWO_PI_OVER_10
    dp5 = flt(2.0 * math.pi / 5.0)
    dp4 = flt(2.0 * math.pi / 4.0)
    dp3 = flt(2.0 * math.pi / 3.0)
    dp2 = flt(2.0 * math.pi / 2.0)
    inv_12pi = flt(1.0 / (12.0 * math.pi))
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
        '  %fov.n2a = select i1 %fov.mid, i32 5, i32 10',
        '  %fov.n2 = select i1 %fov.out, i32 3, i32 %fov.n2a',
        f'  %fov.dp2a = select i1 %fov.mid, float {dp5}, float {dp10}',
        f'  %fov.dp2 = select i1 %fov.out, float {dp3}, float %fov.dp2a',
        '  %fov.n3a = select i1 %fov.mid, i32 4, i32 10',
        '  %fov.n3 = select i1 %fov.out, i32 2, i32 %fov.n3a',
        f'  %fov.dp3a = select i1 %fov.mid, float {dp4}, float {dp10}',
        f'  %fov.dp3 = select i1 %fov.out, float {dp2}, float %fov.dp3a',
        '  %fov.na = select i1 %fov.m2, i32 %fov.n2, i32 10',
        '  %fov.n = select i1 %fov.m3, i32 %fov.n3, i32 %fov.na',
        f'  %fov.dpa = select i1 %fov.m2, float %fov.dp2, float {dp10}',
        '  %fov.dphi = select i1 %fov.m3, float %fov.dp3, float %fov.dpa',
        f'  %fov.inv6n = fmul fast float %fov.dphi, {inv_12pi}',
    ]) + '\n'
    ir = replace_exact(ir, anchor_entry, anchor_entry + prelude)

    # 4. Replace fixed loop trip count 10 with %fov.n.
    ir = replace_exact(ir, '  %694 = icmp eq i32 %692, 10\n', '  %694 = icmp eq i32 %692, %fov.n\n')

    # 5. Sky early-out at the end of %244 (right before entering cone loop %248) when mode >= 1.
    ir = replace_exact(
        ir,
        '  %247 = fmul fast float %245, 0x3FC5555560000000\n  br label %248\n',
        '  %247 = fmul fast float %245, 0x3FC5555560000000\n'
        '  %fov.sky_on = icmp sge i32 %fov.mode, 1\n'
        '  %fov.sky_bits = and i32 %174, 31\n'
        '  %fov.is_sky = icmp eq i32 %fov.sky_bits, 16\n'
        '  %fov.skip_sky = and i1 %fov.sky_on, %fov.is_sky\n'
        '  br i1 %fov.skip_sky, label %695, label %248\n',
    )

    # 6. Merge sky-skip and loop-exit values cleanly at %695 so ao_merge & u0 store stay intact.
    two_pi = flt(2.0 * math.pi)
    post_old = (
        '; <label>:695                                     ; preds = %632\n'
        '  %696 = call float @dx.op.dot3.f32(i32 55, float %689, float %690, float %691, float %689, float %690, float %691)  ; Dot3(ax,ay,az,bx,by,bz)\n'
        '  %697 = call float @dx.op.unary.f32(i32 25, float %696)  ; Rsqrt(value)\n'
        '  %698 = fmul fast float %697, %689\n'
        '  %699 = fmul fast float %697, %690\n'
        '  %700 = fmul fast float %697, %691\n'
    )
    post_new = (
        '; <label>:695                                     ; preds = %632, %244\n'
        f'  %fov.ao_sum = phi float [ %665, %632 ], [ {two_pi}, %244 ]\n'
        '  %fov.bn_x = phi float [ %689, %632 ], [ 0.000000e+00, %244 ]\n'
        '  %fov.bn_y = phi float [ %690, %632 ], [ 0.000000e+00, %244 ]\n'
        '  %fov.bn_z = phi float [ %691, %632 ], [ 1.000000e+00, %244 ]\n'
        '  %fov.mg_ms = phi i32 [ %asym.mg.ms6, %632 ], [ 0, %244 ]\n'
        '  %696 = call float @dx.op.dot3.f32(i32 55, float %fov.bn_x, float %fov.bn_y, float %fov.bn_z, float %fov.bn_x, float %fov.bn_y, float %fov.bn_z)  ; Dot3(ax,ay,az,bx,by,bz)\n'
        '  %697 = call float @dx.op.unary.f32(i32 25, float %696)  ; Rsqrt(value)\n'
        '  %698 = fmul fast float %697, %fov.bn_x\n'
        '  %699 = fmul fast float %697, %fov.bn_y\n'
        '  %700 = fmul fast float %697, %fov.bn_z\n'
    )
    ir = replace_exact(ir, post_old, post_new)
    ir = replace_exact(
        ir,
        '  %715 = fmul fast float %665, 0x3FC45F3060000000\n',
        '  %715 = fmul fast float %fov.ao_sum, 0x3FC45F3060000000\n',
    )
    ir = replace_exact(
        ir,
        '  %asym.mg.lostf = uitofp i32 %asym.mg.ms6 to float\n'
        '  %asym.mg.lost = fmul fast float %asym.mg.lostf, 0x3F91111120000000\n',
        '  %asym.mg.lostf = uitofp i32 %fov.mg_ms to float\n'
        '  %asym.mg.lost = fmul fast float %asym.mg.lostf, %fov.inv6n\n',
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
    p.add_argument('--in', dest='src', type=Path, required=True, help='Shipped asym_ao 33f28d9a0e7a8352.dxil')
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
