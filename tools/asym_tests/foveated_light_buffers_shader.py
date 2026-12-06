"""Layer eye-tracked 16x16-tile-uniform 2x1 / 2x2 coarsening onto RenderLightBuffers (d00d3355390a0877).

Each 16x16 tile is dispatched as 4 (8x8) threadgroups: (even/odd groupId.x) x (groupId.y = 0/1).
Evaluating radial foveation at the 16x16 tile center makes every branch 100% threadgroup-uniform:
  - tier 0 (1x1, fovea or inter-eye seam tile): all 4 threadgroups run (100% bit-identical to shipped).
  - tier 1 (2x1): odd groupId.x threadgroups exit all 64 threads at lm.go (50% fewer waves);
                  even groupId.x threadgroups run 64/64 full lanes over 16x8 at stride-2 X and store 2x1.
  - tier 2 (2x2): 3 of 4 threadgroups (odd groupId.x or groupId.y != 0) exit all 64 threads at lm.go
                  (75% fewer waves); only (even, 0) runs 64/64 full lanes over 16x16 at stride-2 XY and stores 2x2.

Reads live parameters from cb6[12] (bytes 192..207, inside the same 256B D3D12 CBV page,
untouched by the shader which only reads cb6[0]):
  cb6[12].x : packed left/mono gaze UV  (u_u16 | (v_u16 << 16)), 0..65535 -> [0, 1]
  cb6[12].y : packed right gaze UV      (u_u16 | (v_u16 << 16)), 0..65535 -> [0, 1]
  cb6[12].z : packed radial thresholds  (r_in_u16 | (r_out_u16 << 16)), 0..65535 -> [0, 1]
  cb6[12].w : (0x464C4200 | mode)       ("FLB\0" | mode)
              mode 0 = off (1x1 everywhere)
              mode 1 = 2x1 outside r_in (50% threadgroups exit)
              mode 2 = 2x1 in (r_in, r_out], 2x2 outside r_out
              mode 3 = 2x2 outside r_in (75% threadgroups exit)

Without the 0x464C4200 tag in cb6[12].w, mode defaults to 0 (identical to shipped stereo_light_merge).
"""
import argparse
import struct
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / 'hidden_area_tests'))
import ham_shaders as ham  # noqa: E402
import dxil_container as dc  # noqa: E402

TAG_HI24 = 0x464C4200  # "FLB\0"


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
    # 1. Grow cb6 (%COM) metadata size 192 -> 208 so row 12 (bytes 192..207) is in-bounds for DXIL validator.
    ir = replace_exact(
        ir,
        '%COM = type { i32, float, i32, i32, %struct.SContactShadowSettings, [8 x %struct.SKernelDualSpecular] }',
        '%COM = type { i32, float, i32, i32, %struct.SContactShadowSettings, [8 x %struct.SKernelDualSpecular], <4 x i32> }',
    )
    ir = replace_exact(
        ir,
        '!{i32 4, %COM* undef, !"", i32 0, i32 6, i32 1, i32 192, null}',
        '!{i32 4, %COM* undef, !"", i32 0, i32 6, i32 1, i32 208, null}',
    )

    # 2. Split lm.go at `%61 = or i32 %58, %60` / `%62 = add i32 %59, %28`:
    #    evaluate radial foveation at the 16x16 tile center (%58 + 8, %59 + 8), exit redundant whole
    #    threadgroups straight to %1574 (50% for 2x1, 75% for 2x2), and remap surviving full-wave lanes.
    coord_old = (
        '  %61 = or i32 %58, %60\n'
        '  %62 = add i32 %59, %28\n'
    )
    inv_u16 = flt(1.0 / 65535.0)
    coord_new = '\n'.join([
        '  %fov.orig_x = or i32 %58, %60',
        '  %fov.orig_y = add i32 %59, %28',
        '  %fov.r12 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle %21, i32 12)',
        '  %fov.gL = extractvalue %dx.types.CBufRet.i32 %fov.r12, 0',
        '  %fov.gR = extractvalue %dx.types.CBufRet.i32 %fov.r12, 1',
        '  %fov.rad = extractvalue %dx.types.CBufRet.i32 %fov.r12, 2',
        '  %fov.ctl = extractvalue %dx.types.CBufRet.i32 %fov.r12, 3',
        '  %fov.tag = and i32 %fov.ctl, -256',
        f'  %fov.tag_ok = icmp eq i32 %fov.tag, {s32(TAG_HI24)}',
        '  %fov.raw_mode = and i32 %fov.ctl, 255',
        '  %fov.mode = select i1 %fov.tag_ok, i32 %fov.raw_mode, i32 0',
        '  %fov.is_st = icmp ne i32 %lm.dv, 0',
        '  %fov.lw = load i32, i32 addrspace(3)* @"\\01?leftWidth@@3HA", align 4',
        '  %fov.rw = load i32, i32 addrspace(3)* @"\\01?rightWidth@@3IA", align 4',
        '  %fov.cb0 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %25, i32 2)',
        '  %fov.fw = extractvalue %dx.types.CBufRet.f32 %fov.cb0, 0',
        '  %fov.fh = extractvalue %dx.types.CBufRet.f32 %fov.cb0, 1',
        '  %fov.tx_end = add i32 %58, 16',
        '  %fov.in_l = icmp ule i32 %fov.tx_end, %fov.lw',
        '  %fov.in_r = icmp uge i32 %58, %fov.lw',
        '  %fov.no_seam = or i1 %fov.in_l, %fov.in_r',
        '  %fov.seam_ok = select i1 %fov.is_st, i1 %fov.no_seam, i1 true',
        '  %fov.use_r = and i1 %fov.is_st, %fov.in_r',
        '  %fov.lwf = uitofp i32 %fov.lw to float',
        '  %fov.rwf = uitofp i32 %fov.rw to float',
        '  %fov.ew_st = select i1 %fov.use_r, float %fov.rwf, float %fov.lwf',
        '  %fov.ew0 = select i1 %fov.is_st, float %fov.ew_st, float %fov.fw',
        '  %fov.ew = call float @dx.op.binary.f32(i32 35, float %fov.ew0, float 1.000000e+00)  ; FMax(a,b)',
        '  %fov.eh = call float @dx.op.binary.f32(i32 35, float %fov.fh, float 1.000000e+00)  ; FMax(a,b)',
        '  %fov.rx_sub = sub i32 %58, %fov.lw',
        '  %fov.ex_i = select i1 %fov.use_r, i32 %fov.rx_sub, i32 %58',
        '  %fov.ex_f0 = uitofp i32 %fov.ex_i to float',
        '  %fov.ey_f0 = uitofp i32 %59 to float',
        '  %fov.ex_f = fadd fast float %fov.ex_f0, 8.000000e+00',
        '  %fov.ey_f = fadd fast float %fov.ey_f0, 8.000000e+00',
        '  %fov.u = fdiv fast float %fov.ex_f, %fov.ew',
        '  %fov.v = fdiv fast float %fov.ey_f, %fov.eh',
        '  %fov.gp = select i1 %fov.use_r, i32 %fov.gR, i32 %fov.gL',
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
        '  %fov.m1 = icmp eq i32 %fov.mode, 1',
        '  %fov.m2 = icmp eq i32 %fov.mode, 2',
        '  %fov.m3 = icmp uge i32 %fov.mode, 3',
        '  %fov.t_m1 = select i1 %fov.mid, i32 1, i32 0',
        '  %fov.t_m2a = select i1 %fov.mid, i32 1, i32 0',
        '  %fov.t_m2 = select i1 %fov.out, i32 2, i32 %fov.t_m2a',
        '  %fov.t_m3 = select i1 %fov.mid, i32 2, i32 0',
        '  %fov.ta = select i1 %fov.m1, i32 %fov.t_m1, i32 0',
        '  %fov.tb = select i1 %fov.m2, i32 %fov.t_m2, i32 %fov.ta',
        '  %fov.tc = select i1 %fov.m3, i32 %fov.t_m3, i32 %fov.tb',
        '  %fov.tier = select i1 %fov.seam_ok, i32 %fov.tc, i32 0',
        '  %fov.t0 = icmp eq i32 %fov.tier, 0',
        '  %fov.t1 = icmp eq i32 %fov.tier, 1',
        '  %fov.t2 = icmp eq i32 %fov.tier, 2',
        '  %fov.gx1 = and i32 %26, 1',
        '  %fov.odd_gx = icmp ne i32 %fov.gx1, 0',
        '  %fov.gy1 = and i32 %28, 8',
        '  %fov.odd_gy = icmp ne i32 %fov.gy1, 0',
        '  %fov.kill1 = and i1 %fov.t1, %fov.odd_gx',
        '  %fov.not_tl = or i1 %fov.odd_gx, %fov.odd_gy',
        '  %fov.kill2 = and i1 %fov.t2, %fov.not_tl',
        '  %fov.kill = or i1 %fov.kill1, %fov.kill2',
        '  br i1 %fov.kill, label %1574, label %fov.run',
        '',
        'fov.run:                                          ; preds = %lm.go',
        '  %fov.lx = and i32 %29, 7',
        '  %fov.ly = lshr i32 %29, 3',
        '  %fov.rx = shl nuw nsw i32 %fov.lx, 1',
        '  %fov.ry2 = shl nuw nsw i32 %fov.ly, 1',
        '  %fov.px_c = add i32 %58, %fov.rx',
        '  %fov.py_c2 = add i32 %59, %fov.ry2',
        '  %61 = select i1 %fov.t0, i32 %fov.orig_x, i32 %fov.px_c',
        '  %62 = select i1 %fov.t2, i32 %fov.py_c2, i32 %fov.orig_y',
    ]) + '\n'
    ir = replace_exact(ir, coord_old, coord_new)

    # 3. Update any downstream phi nodes whose incoming predecessor was %lm.go -> %fov.run.
    ir = replace_exact(ir, ', %lm.go ]', ', %fov.run ]', count=3)

    # 4. At %1529 exit, replicate u0 (%2) and u1 (%1) to 2x1 (tier >= 1) and 2x2 (tier == 2).
    store_tail_old = (
        '  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %1, i32 %61, i32 %62, i32 undef, float %1571, float %1572, float %1573, float 1.000000e+00, i8 15)  ; TextureStore(srv,coord0,coord1,coord2,value0,value1,value2,value3,mask)\n'
        '  br label %1574\n'
    )
    store_tail_new = '\n'.join([
        '  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %1, i32 %61, i32 %62, i32 undef, float %1571, float %1572, float %1573, float 1.000000e+00, i8 15)  ; TextureStore(srv,coord0,coord1,coord2,value0,value1,value2,value3,mask)',
        '  br i1 %fov.t0, label %1574, label %fov.rep1',
        '',
        'fov.rep1:                                         ; preds = %1529',
        '  %fov.x1 = add i32 %61, 1',
        '  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %2, i32 %fov.x1, i32 %62, i32 undef, float %1552, float %1553, float %1554, float 1.000000e+00, i8 15)  ; TextureStore(srv,coord0,coord1,coord2,value0,value1,value2,value3,mask)',
        '  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %1, i32 %fov.x1, i32 %62, i32 undef, float %1571, float %1572, float %1573, float 1.000000e+00, i8 15)  ; TextureStore(srv,coord0,coord1,coord2,value0,value1,value2,value3,mask)',
        '  br i1 %fov.t2, label %fov.rep2, label %1574',
        '',
        'fov.rep2:                                         ; preds = %fov.rep1',
        '  %fov.y1 = add i32 %62, 1',
        '  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %2, i32 %61, i32 %fov.y1, i32 undef, float %1552, float %1553, float %1554, float 1.000000e+00, i8 15)  ; TextureStore(srv,coord0,coord1,coord2,value0,value1,value2,value3,mask)',
        '  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %1, i32 %61, i32 %fov.y1, i32 undef, float %1571, float %1572, float %1573, float 1.000000e+00, i8 15)  ; TextureStore(srv,coord0,coord1,coord2,value0,value1,value2,value3,mask)',
        '  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %2, i32 %fov.x1, i32 %fov.y1, i32 undef, float %1552, float %1553, float %1554, float 1.000000e+00, i8 15)  ; TextureStore(srv,coord0,coord1,coord2,value0,value1,value2,value3,mask)',
        '  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %1, i32 %fov.x1, i32 %fov.y1, i32 undef, float %1571, float %1572, float %1573, float 1.000000e+00, i8 15)  ; TextureStore(srv,coord0,coord1,coord2,value0,value1,value2,value3,mask)',
        '  br label %1574',
    ]) + '\n'
    ir = replace_exact(ir, store_tail_old, store_tail_new)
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
    p.add_argument('--in', dest='src', type=Path, required=True, help='Shipped stereo_light_merge d00d3355390a0877.dxil')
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
