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
                           mid ring (and outer step < 4) runs 4 cardinal taps (skips all 4 diagonal
                           corner weight computations, t2/t3 geometry fetches, and t1 radiance loads)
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


def verify_source_dxbc(raw: bytes, expected_hash: str, origin: str) -> None:
    if len(raw) < 32 or raw[:4] != b'DXBC':
        raise ValueError(f'{origin}: slice for {expected_hash} is not a DXBC container ({len(raw)} B)')
    actual = f'{ham.fnv1a(raw):016x}'
    if actual != expected_hash:
        raise ValueError(
            f'{origin}: FNV-1a mismatch for {expected_hash} (got {actual}, {len(raw)} B) '
            '— cache offsets or source file do not match Patch 2.51'
        )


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


def patch_prepass(
    ir: str,
    *,
    cb_handle: str,
    tile_x: str,
    tile_y: str,
    rect_w: str,
    rect_h: str,
    blur_cmp: str,
    blur_lbl: str,
    copy_lbl: str,
) -> str:
    """Patch RELAX_Diffuse_PrePass (7fec4fb5) or RELAX_Specular_PrePass (968cd949)."""
    ir = grow_cb6_metadata(ir, 704)
    old_br = f'  br i1 {blur_cmp}, label {blur_lbl}, label {copy_lbl}\n'
    fov_block = emit_foveation_eval(cb_handle, tile_x, tile_y, rect_w, rect_h)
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


def hoist_and_gate_diag_blocks(ir: str, diag_specs: list[tuple[str, str, str, str]]) -> str:
    """Split each diagonal corner block (gate_lbl -> take_lbl -> skip_lbl) so all diagonal-only
    texture loads (t2/t3 normal/viewZ) and bilateral weight ALU sit behind `br i1 %fov.keep_diag`.

    Only the small transitive closure of pure-ALU defs referenced by later cardinal taps remains
    in `gate_lbl`; `skip_lbl` PHIs gain an incoming edge from `fov.diag{idx}` carrying the exact
    same pre-tap accumulator value.
    """
    lines = ir.splitlines()
    blocks: list[list] = []
    cur_lbl, cur_start = '__prologue__', 0
    for i, l in enumerate(lines):
        m = re.match(r'^; <label>:(\d+)\b', l)
        if m:
            blocks.append([cur_lbl, cur_start, i, lines[cur_start:i]])
            cur_lbl, cur_start = m.group(1), i
        elif re.match(r'^(fov\.\w+):', l):
            blocks.append([cur_lbl, cur_start, i, lines[cur_start:i]])
            cur_lbl, cur_start = re.match(r'^(fov\.\w+):', l).group(1), i
    blocks.append([cur_lbl, cur_start, len(lines), lines[cur_start:]])
    bmap = {b[0]: b for b in blocks}

    for idx, (gate_lbl, cond, take_lbl, skip_lbl) in enumerate(diag_specs):
        gb = bmap[gate_lbl]
        sb = bmap[skip_lbl]
        header = gb[3][0]
        raw_body = [l for l in gb[3][1:] if l.strip()]

        expected_term = f'  br i1 {cond}, label %{take_lbl}, label %{skip_lbl}'
        if raw_body[-1] != expected_term:
            raise ValueError(f'Diag[{idx}] block %{gate_lbl} terminator mismatch: {raw_body[-1]!r}')

        def_map: dict[str, str] = {}
        for l in raw_body[:-1]:
            m = re.match(r'^\s*(%\d+)\s*=\s*(.*)', l)
            if m:
                def_map[m.group(1)] = l

        # All IR outside gate_lbl and take_lbl determines which defs escape to later taps.
        other_text = '\n'.join(
            l for b in blocks if b[0] not in (gate_lbl, take_lbl) for l in b[3]
        )
        keep: set[str] = set()
        for reg, l in def_map.items():
            if '= phi ' in l or re.search(rf'{re.escape(reg)}\b', other_text):
                keep.add(reg)

        # Transitive dependency closure inside gate_lbl.
        changed = True
        while changed:
            changed = False
            for reg in list(keep):
                rhs = def_map[reg].split('=', 1)[1]
                for dep in re.findall(r'%\d+', rhs):
                    if dep in def_map and dep not in keep:
                        keep.add(dep)
                        changed = True

        kept_lines = [l for l in raw_body[:-1] if (m := re.match(r'^\s*(%\d+)\s*=', l)) and m.group(1) in keep]
        diag_lines = [l for l in raw_body if l not in kept_lines]

        if any('textureLoad' in l for l in kept_lines):
            raise RuntimeError(f'Diag[{idx}] block %{gate_lbl} unexpectedly kept a textureLoad in escape closure')
        if sum(1 for l in diag_lines if 'textureLoad' in l) < 2:
            raise RuntimeError(f'Diag[{idx}] block %{gate_lbl} expected >=2 gated textureLoads')

        diag_lbl = f'fov.diag{idx}'
        gb[3] = [
            header,
            *kept_lines,
            f'  br i1 %fov.keep_diag, label %{diag_lbl}, label %{skip_lbl}',
            '',
            f'{diag_lbl}:                                        ; preds = %{gate_lbl}',
            *diag_lines,
            '',
        ]

        # Update skip_lbl PHIs: duplicate the [ val, %gate_lbl ] incoming edge for %fov.diag{idx}.
        new_skip: list[str] = []
        phi_updated = 0
        phi_edge_re = re.compile(rf'(\[\s*[^,\]]+,\s*%{re.escape(gate_lbl)}\s*\])')
        for l in sb[3]:
            if '= phi ' in l and f'%{gate_lbl}' in l:
                m = phi_edge_re.search(l)
                if not m:
                    raise ValueError(f'Could not parse PHI edge for %{gate_lbl} in %{skip_lbl}: {l}')
                dup = m.group(1).replace(f'%{gate_lbl}', f'%{diag_lbl}')
                l = l + ', ' + dup
                phi_updated += 1
            new_skip.append(l)
        if phi_updated == 0:
            raise ValueError(f'Expected PHI updates in %{skip_lbl} for %{gate_lbl}')
        sb[3] = new_skip

    rebuilt = '\n'.join(l for b in blocks for l in b[3]) + '\n'
    return renumber_unnamed_ssa(rebuilt)


def renumber_unnamed_ssa(ir: str) -> str:
    """Renumber all unnamed basic-block labels and SSA values inside the function body sequentially
    (preserving %0 for the implicit entry block) so LLVM 3.7 assembly stays strictly monotonic."""
    m_start = re.search(r'^define [^\n]+\{\n', ir, re.MULTILINE)
    if not m_start:
        raise ValueError('Could not locate function start for SSA renumbering')
    m_end = re.search(r'^\}\n', ir[m_start.end():], re.MULTILINE)
    if not m_end:
        raise ValueError('Could not locate function end for SSA renumbering')
    head = ir[:m_start.end()]
    body = ir[m_start.end():m_start.end() + m_end.start()]
    tail = ir[m_start.end() + m_end.start():]

    mapping: dict[str, str] = {'0': '0'}
    nxt = 1
    for line in body.splitlines():
        ml = re.match(r'^; <label>:(\d+)\b', line)
        if ml:
            mapping[ml.group(1)] = str(nxt)
            nxt += 1
            continue
        md = re.match(r'^\s*%(\d+)\s*=', line)
        if md:
            mapping[md.group(1)] = str(nxt)
            nxt += 1

    body = re.sub(
        r'(; <label>:)(\d+)\b',
        lambda m: m.group(1) + mapping.get(m.group(2), m.group(2)),
        body,
    )
    body = re.sub(
        r'(?<!\w)%(\d+)\b',
        lambda m: '%' + mapping.get(m.group(1), m.group(1)),
        body,
    )
    return head + body + tail


def patch_atrous(
    ir: str,
    *,
    cb_handle: str,
    t1_handle: str,
    u0_handle: str,
    tx: str,
    ty: str,
    tile_x: str,
    tile_y: str,
    rect_w: str,
    rect_h: str,
    entry_lbl: str,
    exit_lbl: str,
    diag_specs: list[tuple[str, str, str, str]],
) -> str:
    """Patch RELAX_Specular_Atrous (7344229b) or RELAX_Diffuse_Atrous (52f40e2d).

    1. At start of entry_lbl (right after tile mask, bounds, and viewZ > zMax early-out),
       compute 16x16-tile-uniform foveation and gStepSize = cb6[44].x.
       Skip entire pass via verbatim center copy (u0[xy] = t1[xy]) when:
         mode == 1: outer && stepSize >= 4
         mode >= 2: outer || (mid && stepSize >= 4)
    2. For non-skipped mid-ring passes, split each of the 4 diagonal corner blocks behind
       `br i1 %fov.keep_diag` so all diagonal t2/t3 geometry loads, bilateral weight ALU, and
       t1 radiance loads are skipped (only the 4 cardinal cross taps execute).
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
        f'  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle {u0_handle}, i32 {tx}, i32 {ty}, i32 undef, float %fov.c0, float %fov.c1, float %fov.c2, float %fov.c3, i8 15)  ; TextureStore(srv,coord0,coord1,coord2,value0,value1,value2,value3,mask)',
        f'  br label %{exit_lbl}',
        '',
        f'fov.work:                                         ; preds = %{entry_lbl}',
    ]) + '\n'
    ir = replace_exact(ir, m.group(1), preamble)

    # Update PHI nodes referencing entry_lbl as predecessor (now %fov.work).
    ir = re.sub(
        rf'(^\s*%\d+\s*=\s*phi\b[^\n]*),\s*%{re.escape(entry_lbl)}\s*\]',
        r'\1, %fov.work ]',
        ir,
        flags=re.MULTILINE,
    )

    return hoist_and_gate_diag_blocks(ir, diag_specs)


def patch_by_hash(h: str, ir: str) -> str:
    if h == '7fec4fb5202dad49':
        return patch_prepass(
            ir,
            cb_handle='%7', tile_x='%21', tile_y='%24', rect_w='%13', rect_h='%14',
            blur_cmp='%262', blur_lbl='%263', copy_lbl='%1743',
        )
    if h == '968cd949979bd459':
        return patch_prepass(
            ir,
            cb_handle='%7', tile_x='%21', tile_y='%24', rect_w='%13', rect_h='%14',
            blur_cmp='%316', blur_lbl='%317', copy_lbl='%2122',
        )
    if h == '7344229b9c3a5606':
        return patch_atrous(
            ir,
            cb_handle='%9',
            t1_handle='%7',
            u0_handle='%1',
            tx='%10',
            ty='%11',
            tile_x='%12',
            tile_y='%13',
            rect_w='%18',
            rect_h='%21',
            entry_lbl='34',
            exit_lbl='1650',
            diag_specs=[
                ('314', '%476', '477', '503'),
                ('671', '%813', '814', '840'),
                ('1161', '%1300', '1301', '1327'),
                ('1483', '%1612', '1613', '1639'),
            ],
        )
    if h == '52f40e2d2f20236d':
        return patch_atrous(
            ir,
            cb_handle='%8',
            t1_handle='%6',
            u0_handle='%1',
            tx='%9',
            ty='%10',
            tile_x='%11',
            tile_y='%12',
            rect_w='%17',
            rect_h='%20',
            entry_lbl='33',
            exit_lbl='1269',
            diag_specs=[
                ('261', '%376', '377', '402'),
                ('530', '%633', '634', '659'),
                ('900', '%1000', '1001', '1026'),
                ('1142', '%1232', '1233', '1258'),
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
                verify_source_dxbc(raw, h, str(src_path))
            else:
                off, sz = CACHE_SHADERS[h]
                raw = cache_bytes[off:off + sz]
                if len(raw) != sz:
                    raise ValueError(f'{args.cache}: truncated slice for {h} ({len(raw)} != {sz})')
                verify_source_dxbc(raw, h, f'{args.cache}@{off}')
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
