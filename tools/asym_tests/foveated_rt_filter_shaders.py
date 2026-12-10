"""Layer eye-tracked 16x16-tile-uniform foveation onto the 4 pure-spatial NRD ReLAX compute shaders
inside RayTracingFilterOutput (0x3568FA0 on Patch 2.51):
  - 7fec4fb5202dad49 : RELAX_Diffuse_PrePass   (704 B cb6, 0.56 ms)
  - 968cd949979bd459 : RELAX_Specular_PrePass  (704 B cb6, 0.49 ms)
  - 7344229b9c3a5606 : RELAX_Specular_Atrous   (712 B cb6, 0.99 ms, 4 passes/eye)
  - 52f40e2d2f20236d : RELAX_Diffuse_Atrous    (712 B cb6, 0.69 ms, 4 passes/eye)

All 4 shaders share the same cb6 layout (%hostlayout.globalConstants) inside a 768 B D3D12 CBV page.
We extend cb6 to 736 B and read live per-eye foveation parameters from cb6[45] (bytes 720..735):
  cb6[45].x : packed eye gaze UV       (u_u16 | (v_u16 << 16)), 0..65535 -> [0, 1]
  cb6[45].y : packed radial thresholds (r_in_u16 | (r_out_u16 << 16)), 0..65535 -> [0, 1]
  cb6[45].z : (0x46525400 | mode)      ("FRT\\0" | mode)
              mode 0 = off (bit-exact native)
              mode 1 = Balanced:
                - PrePass: outer ring skips 8-tap Poisson blur (built-in center copy after checkerboard)
                - A-Trous: outer ring skips gStepSize >= 4 passes (center copy u0 = t1);
                           mid ring (and outer step < 4) runs 4 cardinal taps (skips 4 diagonal corners)
              mode 2 = High:
                - PrePass: mid + outer rings skip 8-tap Poisson blur
                - A-Trous: outer ring skips all 4 non-smem A-Trous passes (center copy u0 = t1);
                           mid ring skips gStepSize >= 4 passes and runs 4 cardinal taps on step < 4

Without the 0x46525400 magic tag in cb6[45].z, mode defaults to 0 (bit-exact native).
"""
import argparse
import re
import struct
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE.parent / 'hidden_area_tests'))
import ham_shaders as ham  # noqa: E402
import dxil_container as dc  # noqa: E402

TAG_HI24 = 0x46525400  # "FRT\0"

HASHES = (
    '7fec4fb5202dad49',
    '968cd949979bd459',
    '7344229b9c3a5606',
    '52f40e2d2f20236d',
)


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


def grow_cb6_metadata(ir: str, orig_bytes: int) -> str:
    if orig_bytes == 704:
        # 44 rows -> append row 44 pad + row 45 control = 736 B
        m = re.search(r'(%hostlayout\.globalConstants = type \{ [^\n]+)( \})', ir)
        if not m:
            raise ValueError('Could not find %hostlayout.globalConstants type definition')
        ir = replace_exact(ir, m.group(0), m.group(1) + ', <4 x i32>, <4 x i32> }')
        ir = replace_exact(
            ir,
            '!{i32 0, %hostlayout.globalConstants* undef, !"", i32 0, i32 6, i32 1, i32 704, null}',
            '!{i32 0, %hostlayout.globalConstants* undef, !"", i32 0, i32 6, i32 1, i32 736, null}',
        )
    elif orig_bytes == 712:
        # 44 rows + 2 i32s -> append 2 i32s (finish row 44) + row 45 control = 736 B
        m = re.search(r'(%hostlayout\.globalConstants = type \{ [^\n]+)( \})', ir)
        if not m:
            raise ValueError('Could not find %hostlayout.globalConstants type definition')
        ir = replace_exact(ir, m.group(0), m.group(1) + ', i32, i32, <4 x i32> }')
        ir = replace_exact(
            ir,
            '!{i32 0, %hostlayout.globalConstants* undef, !"", i32 0, i32 6, i32 1, i32 712, null}',
            '!{i32 0, %hostlayout.globalConstants* undef, !"", i32 0, i32 6, i32 1, i32 736, null}',
        )
    else:
        raise ValueError(f'Unexpected cb6 size {orig_bytes}')
    return ir


def emit_foveation_eval(cb_handle: str, tile_origin_x: str, tile_origin_y: str, rect_w: str, rect_h: str) -> str:
    """Emit 16x16-tile-uniform evaluation of (%fov.mode, %fov.mid, %fov.out) from cb6[45]."""
    inv_u16 = flt(1.0 / 65535.0)
    return '\n'.join([
        f'  %fov.r45 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {cb_handle}, i32 45)',
        '  %fov.gp = extractvalue %dx.types.CBufRet.i32 %fov.r45, 0',
        '  %fov.rad = extractvalue %dx.types.CBufRet.i32 %fov.r45, 1',
        '  %fov.ctl = extractvalue %dx.types.CBufRet.i32 %fov.r45, 2',
        '  %fov.tag = and i32 %fov.ctl, -256',
        f'  %fov.tag_ok = icmp eq i32 %fov.tag, {s32(TAG_HI24)}',
        '  %fov.raw_mode = and i32 %fov.ctl, 255',
        '  %fov.mode = select i1 %fov.tag_ok, i32 %fov.raw_mode, i32 0',
        f'  %fov.cx = add i32 {tile_origin_x}, 8',
        f'  %fov.cy = add i32 {tile_origin_y}, 8',
        '  %fov.cxf = sitofp i32 %fov.cx to float',
        '  %fov.cyf = sitofp i32 %fov.cy to float',
        f'  %fov.wf0 = sitofp i32 {rect_w} to float',
        f'  %fov.hf0 = sitofp i32 {rect_h} to float',
        '  %fov.wf = call float @dx.op.binary.f32(i32 35, float %fov.wf0, float 1.000000e+00)  ; FMax(a,b)',
        '  %fov.hf = call float @dx.op.binary.f32(i32 35, float %fov.hf0, float 1.000000e+00)  ; FMax(a,b)',
        '  %fov.u = fdiv fast float %fov.cxf, %fov.wf',
        '  %fov.v = fdiv fast float %fov.cyf, %fov.hf',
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
    ])


def patch_prepass(ir: str, blur_cmp: str, blur_lbl: str, copy_lbl: str) -> str:
    """Patch RELAX_Diffuse_PrePass (7fec4fb5) or RELAX_Specular_PrePass (968cd949)."""
    ir = grow_cb6_metadata(ir, 704)
    old_br = f'  br i1 {blur_cmp}, label {blur_lbl}, label {copy_lbl}\n'
    fov_block = emit_foveation_eval('%7', '%21', '%24', '%13', '%14')
    new_br = '\n'.join([
        fov_block,
        '  %fov.m1 = icmp eq i32 %fov.mode, 1',
        '  %fov.m2 = icmp uge i32 %fov.mode, 2',
        '  %fov.skip1 = and i1 %fov.m1, %fov.out',
        '  %fov.skip2 = and i1 %fov.m2, %fov.mid',
        '  %fov.skip = or i1 %fov.skip1, %fov.skip2',
        '  %fov.run_blur = xor i1 %fov.skip, true',
        f'  %fov.do_blur = and i1 {blur_cmp}, %fov.run_blur',
        f'  br i1 %fov.do_blur, label {blur_lbl}, label {copy_lbl}',
    ]) + '\n'
    return replace_exact(ir, old_br, new_br)


def patch_atrous(
    ir: str,
    *,
    cb_handle: str,
    t1_handle: str,
    tx: str,
    ty: str,
    tile_x: str,
    tile_y: str,
    rect_w: str,
    rect_h: str,
    entry_lbl: str,
    exit_lbl: str,
    diag_gates: list[tuple[str, str, str]],
) -> str:
    """Patch RELAX_Specular_Atrous (7344229b) or RELAX_Diffuse_Atrous (52f40e2d).

    1. At start of entry_lbl (right after tile mask, bounds, and viewZ > zMax early-out),
       compute 16x16-tile-uniform foveation and gStepSize = cb6[44].x.
       Skip entire pass via verbatim center copy (u0[xy] = t1[xy]) when:
         mode == 1: outer && stepSize >= 4
         mode >= 2: outer || (mid && stepSize >= 4)
    2. For non-skipped mid-ring passes, gate the 4 diagonal corner t1 accumulation branches
       (diag_gates) with %fov.keep_diag so only the 4 cardinal cross taps accumulate.
    """
    ir = grow_cb6_metadata(ir, 712)

    lbl_header_re = re.compile(rf'^(; <label>:{entry_lbl}\b[^\n]*\n)', re.MULTILINE)
    m = lbl_header_re.search(ir)
    if not m:
        raise ValueError(f'Could not find label {entry_lbl}')
    fov_eval = emit_foveation_eval(cb_handle, '%fov.org_x', '%fov.org_y', rect_w, rect_h)
    preamble = '\n'.join([
        m.group(1).rstrip('\n'),
        f'  %fov.org_x = shl i32 {tile_x}, 4',
        f'  %fov.org_y = shl i32 {tile_y}, 4',
        fov_eval,
        f'  %fov.r44 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {cb_handle}, i32 44)',
        '  %fov.step = extractvalue %dx.types.CBufRet.i32 %fov.r44, 0',
        '  %fov.wide = icmp uge i32 %fov.step, 4',
        '  %fov.m1 = icmp eq i32 %fov.mode, 1',
        '  %fov.m2 = icmp uge i32 %fov.mode, 2',
        '  %fov.on = icmp ne i32 %fov.mode, 0',
        '  %fov.skip1a = and i1 %fov.out, %fov.wide',
        '  %fov.skip1 = and i1 %fov.m1, %fov.skip1a',
        '  %fov.skip2a = and i1 %fov.mid, %fov.wide',
        '  %fov.skip2b = or i1 %fov.out, %fov.skip2a',
        '  %fov.skip2 = and i1 %fov.m2, %fov.skip2b',
        '  %fov.skip_pass = or i1 %fov.skip1, %fov.skip2',
        '  %fov.drop_diag = and i1 %fov.on, %fov.mid',
        '  %fov.keep_diag = xor i1 %fov.drop_diag, true',
        '  br i1 %fov.skip_pass, label %fov.copy, label %fov.work',
        '',
        f'fov.copy:                                         ; preds = %{entry_lbl}',
        f'  %fov.c = call %dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32 66, %dx.types.Handle {t1_handle}, i32 0, i32 {tx}, i32 {ty}, i32 undef, i32 undef, i32 undef, i32 undef)  ; TextureLoad(srv,mipLevelOrSampleCount,coord0,coord1,coord2,offset0,offset1,offset2)',
        '  %fov.c0 = extractvalue %dx.types.ResRet.f32 %fov.c, 0',
        '  %fov.c1 = extractvalue %dx.types.ResRet.f32 %fov.c, 1',
        '  %fov.c2 = extractvalue %dx.types.ResRet.f32 %fov.c, 2',
        '  %fov.c3 = extractvalue %dx.types.ResRet.f32 %fov.c, 3',
        f'  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %1, i32 {tx}, i32 {ty}, i32 undef, float %fov.c0, float %fov.c1, float %fov.c2, float %fov.c3, i8 15)  ; TextureStore(srv,coord0,coord1,coord2,value0,value1,value2,value3,mask)',
        f'  br label %{exit_lbl}',
        '',
        f'fov.work:                                         ; preds = %{entry_lbl}',
    ]) + '\n'
    ir = replace_exact(ir, m.group(1), preamble)

    # Fix any PHI inside the shader that referenced the original entry_lbl as predecessor (now %fov.work).
    ir = ir.replace(f', %{entry_lbl} ]', ', %fov.work ]')

    # Gate the 4 diagonal corner t1-accumulation branches with %fov.keep_diag.
    for idx, (cond, take_lbl, skip_lbl) in enumerate(diag_gates):
        old_br = f'  br i1 {cond}, label {take_lbl}, label {skip_lbl}\n'
        new_br = (
            f'  %fov.dg{idx} = and i1 {cond}, %fov.keep_diag\n'
            f'  br i1 %fov.dg{idx}, label {take_lbl}, label {skip_lbl}\n'
        )
        ir = replace_exact(ir, old_br, new_br)

    return ir


def patch_by_hash(h: str, ir: str) -> str:
    if h == '7fec4fb5202dad49':
        return patch_prepass(ir, '%262', '%263', '%1743')
    if h == '968cd949979bd459':
        return patch_prepass(ir, '%316', '%317', '%2122')
    if h == '7344229b9c3a5606':
        return patch_atrous(
            ir,
            cb_handle='%9',
            t1_handle='%7',
            tx='%10',
            ty='%11',
            tile_x='%12',
            tile_y='%13',
            rect_w='%18',
            rect_h='%21',
            entry_lbl='34',
            exit_lbl='1650',
            diag_gates=[
                ('%476', '%477', '%503'),
                ('%813', '%814', '%840'),
                ('%1300', '%1301', '%1327'),
                ('%1612', '%1613', '%1639'),
            ],
        )
    if h == '52f40e2d2f20236d':
        return patch_atrous(
            ir,
            cb_handle='%8',
            t1_handle='%6',
            tx='%9',
            ty='%10',
            tile_x='%11',
            tile_y='%12',
            rect_w='%17',
            rect_h='%20',
            entry_lbl='33',
            exit_lbl='1269',
            diag_gates=[
                ('%376', '%377', '%402'),
                ('%633', '%634', '%659'),
                ('%1000', '%1001', '%1026'),
                ('%1232', '%1233', '%1258'),
            ],
        )
    raise ValueError(f'Unknown hash {h}')


DEFAULT_CACHE = Path(r'C:\Program Files (x86)\Steam\steamapps\common\Cyberpunk 2077\engine\staticshader_final.cache')

# Exact byte (offset, length) in Cyberpunk 2077 2.51 staticshader_final.cache:
CACHE_SHADERS = {
    '7fec4fb5202dad49': (10517113, 13044),
    '968cd949979bd459': (13672515, 15364),
    '7344229b9c3a5606': (15171331, 12780),
    '52f40e2d2f20236d': (10280841, 10120),
}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument(
        '--cache',
        type=Path,
        default=DEFAULT_CACHE,
        help='Cyberpunk 2077 staticshader_final.cache (used when --source is not set)',
    )
    p.add_argument(
        '--source',
        type=Path,
        default=None,
        help='Optional directory containing original unpatched .dxil files',
    )
    p.add_argument(
        '--out',
        type=Path,
        default=ROOT / 'src/Shaders/stereo_rt',
        help='Output directory for patched & signed .dxil files',
    )
    args = p.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    cache_bytes = None if args.source is not None else args.cache.read_bytes()

    with tempfile.TemporaryDirectory() as tmp:
        tmp_dir = Path(tmp)
        for h in HASHES:
            if args.source is not None:
                src_path = args.source / f'{h}.dxil'
                if not src_path.exists():
                    raise FileNotFoundError(f'Missing source shader: {src_path}')
                raw = src_path.read_bytes()
            else:
                off, sz = CACHE_SHADERS[h]
                raw = cache_bytes[off:off + sz]
            ir = ham.disassemble(raw, tmp_dir)
            patched_ir = patch_by_hash(h, ir)
            signed = ham.assemble(patched_ir, tmp_dir)
            if dc.dxil_hash(signed) != signed[4:20]:
                raise RuntimeError(f'DXIL validator hash mismatch for {h}')
            out_path = args.out / f'{h}.dxil'
            out_path.write_bytes(signed)
            print(f'OK {h}: {len(raw)} -> {len(signed)} bytes (DXIL validated & signed) -> {out_path}')


if __name__ == '__main__':
    main()
