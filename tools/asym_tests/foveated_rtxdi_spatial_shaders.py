"""Layer eye-tracked whole-warp 32x16-block-aligned 2x1 / 2x2 / 4x2 / 4x4 foveation onto
Cyberpunk 2077 2.51 RTXDI Spatial Resampling compute shader (`daaa30290bfe1178`, cs_6_5,
NumThreads=(32,16,1), 0 barriers, 0 groupshared, 0 rays) via gCommonConstants cb6[207]:

  * Gated on cb6[207].z ("FRT\\0" | mode >= 1), cb6[207].w bit 24 (CyberpunkVR_FoveatedRtxdiSpatial=1),
    non-checkerboard full-res dispatches (cb6[101].x == 0), and interior 32x16 tiles
    (px < (W & ~31) && py < (H & ~15)). Otherwise bit-exact native 1x1.
  * Because NumThreads=(32,16,1) places each 32-lane warp on one full horizontal row (ly = 0..15):
      - Tier 1 (2x1): retire ly >= 8  ( 8/16 = 50.00% whole-warp retirement)
      - Tier 2 (2x2): retire ly >= 4  (12/16 = 75.00% whole-warp retirement)
      - Tier 3 (4x2): retire ly >= 2  (14/16 = 87.50% whole-warp retirement)
      - Tier 4 (4x4): retire ly >= 1  (15/16 = 93.75% whole-warp retirement)
  * Surviving warps perform full-quality spatial resampling + 5-tap BRDF factor (preserving
    downstream Final Shading BVH coherence) and replicate both per-pixel outputs via a
    warp-uniform 1D counted loop:
      - 16x16-tiled lightReservoirs (u2): idx + ((dy << 4) | dx)
      - 2D UAV brdfFactor (u11):          (px_eff + dx, py_eff + dy)
"""
import argparse
import re
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE.parent / 'hidden_area_tests'))
sys.path.insert(0, str(HERE))
import ham_shaders as ham  # noqa: E402
import dxil_container as dc  # noqa: E402
import stereo_rt_shaders as srt  # noqa: E402
import foveated_rt_trace_shaders as frt  # noqa: E402
import foveated_pt_shaders as fpt  # noqa: E402
import foveated_rtxdi_shaders as frtx  # noqa: E402

SPATIAL_HASHES = [
    'daaa30290bfe1178',  # RTXDI Spatial Resampling + 5-tap BRDF Factor (cs_6_5, 32x16x1)
]


def verify_32x16_remaps() -> None:
    """Exhaustively prove all 4 (32,16,1) compaction remaps are bijective and intra-16x16."""
    specs = [
        (1, 2, 1, lambda lx, ly: (ly & 8) != 0,  lambda lx, ly: ((lx & 15) << 1, (ly << 1) | (lx >> 4))),
        (2, 2, 2, lambda lx, ly: (ly & 12) != 0, lambda lx, ly: ((lx & 15) << 1, ((ly << 1) | (lx >> 4)) << 1)),
        (3, 4, 2, lambda lx, ly: (ly & 14) != 0, lambda lx, ly: ((lx & 7) << 2,  ((ly << 2) | (lx >> 3)) << 1)),
        (4, 4, 4, lambda lx, ly: (ly & 15) != 0, lambda lx, ly: ((lx & 7) << 2,  (lx >> 3) << 2)),
    ]
    for tier, bw, bh, skip_fn, map_fn in specs:
        seen: set[tuple[int, int]] = set()
        survivors = 0
        for ly in range(16):
            for lx in range(32):
                if skip_fn(lx, ly):
                    continue
                survivors += 1
                px, py = map_fn(lx, ly)
                assert px % bw == 0 and py % bh == 0, f'tier {tier}: unaligned ({px},{py})'
                assert (px & 15) + bw <= 16 and (py & 15) + bh <= 16, f'tier {tier}: crosses 16x16 at ({px},{py})'
                for dy in range(bh):
                    for dx in range(bw):
                        pt = (px + dx, py + dy)
                        assert pt not in seen, f'tier {tier}: overlap at {pt}'
                        seen.add(pt)
        assert survivors == 512 // (bw * bh), f'tier {tier}: unexpected survivors {survivors}'
        assert len(seen) == 512, f'tier {tier}: covered {len(seen)}/512 pixels'


def extract_cs_span(ir: str) -> tuple[int, int]:
    m = re.search(r'define void @cs_main_\(\)[^\n]*\{.*?\n\}', ir, re.S)
    if not m:
        raise ValueError('Could not locate cs_main_ function')
    return m.start(), m.end()


def patch_rtxdi_spatial_cs(ir: str, shader_hash: str) -> tuple[str, dict]:
    ir = frt.grow_cb6_3300_to_3328(ir, 'gCommonConstants')
    start, end = extract_cs_span(ir)
    fn = ir[start:end]

    m0 = re.search(r'define void @cs_main_\(\)[^\n]*\{.*?(?=\n; <label>:)', fn, re.S)
    if not m0:
        raise ValueError(f'{shader_hash}: missing bb %0')
    bb0 = m0.group(0)

    m_cb = re.search(r'  (%\d+) = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 2, i32 \d+, i32 6, i1 false\)', bb0)
    m_u2 = re.search(r'  (%\d+) = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 1, i32 \d+, i32 2, i1 false\)', bb0)
    m_u11 = re.search(r'  (%\d+) = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 1, i32 \d+, i32 11, i1 false\)', bb0)
    m_px = re.search(r'  (%\d+) = call i32 @dx\.op\.threadId\.i32\(i32 93, i32 0\)', bb0)
    m_py = re.search(r'  (%\d+) = call i32 @dx\.op\.threadId\.i32\(i32 93, i32 1\)', bb0)
    m_c58 = re.search(r'  (%\d+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle %\d+, i32 58\)', bb0)
    m_c101 = re.search(
        r'  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle %\d+, i32 101\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \1, 0\n'
        r'  (%\d+) = icmp eq i32 \2, 0\n'
        r'  br i1 \3, label (%\d+), label (%\d+)\n',
        bb0,
    )
    if not (m_cb and m_u2 and m_u11 and m_px and m_py and m_c58 and m_c101):
        raise ValueError(f'{shader_hash}: missing expected bb %0 prologue anchors')

    cb_h, u2_h, u11_h = m_cb.group(1), m_u2.group(1), m_u11.group(1)
    px_reg, py_reg, c58_reg = m_px.group(1), m_py.group(1), m_c58.group(1)
    is_fullres_reg, full_lbl, chk_lbl = m_c101.group(3), m_c101.group(4), m_c101.group(5)

    m_wh = re.search(
        rf'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 {re.escape(c58_reg)}, 0\n'
        rf'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 {re.escape(c58_reg)}, 1\n'
        r'  (%\d+) = fptoui float \1 to i32\n'
        r'  (%\d+) = fptoui float \2 to i32\n',
        bb0,
    )
    if not m_wh:
        raise ValueError(f'{shader_hash}: missing W/H fptoui from cb6[58]')
    wi_reg, hi_reg = m_wh.group(3), m_wh.group(4)

    m_full_phi = re.search(
        rf'  (%\d+) = phi i32 \[ %\d+, {re.escape(chk_lbl)} \], \[ {re.escape(px_reg)}, %0 \]',
        fn,
    )
    if not m_full_phi:
        raise ValueError(f'{shader_hash}: missing expected checkerboard phi in {full_lbl}')
    full_x_reg = m_full_phi.group(1)

    # Confirm px_reg/py_reg are unused in bb %0 besides their definitions.
    bb0_stripped = bb0.replace(m_px.group(0), '').replace(m_py.group(0), '')
    if re.search(rf'{re.escape(px_reg)}(?!\d)|{re.escape(py_reg)}(?!\d)', bb0_stripped):
        raise ValueError(f'{shader_hash}: unexpected use of px/py in bb %0')

    br_line = f'  br i1 {is_fullres_reg}, label {full_lbl}, label {chk_lbl}\n'
    assert bb0.endswith(br_line), f'{shader_hash}: bb %0 does not end with expected checkerboard branch'

    inv_u16 = frt.flt(1.0 / 65535.0)
    eval_lines = [
        # Threadgroup-uniform (32x16) evaluation of cb6[207].x/y/z/w so all 16 warps agree 100%.
        f'  %fov.inv_w = extractvalue %dx.types.CBufRet.f32 {c58_reg}, 2',
        f'  %fov.inv_h = extractvalue %dx.types.CBufRet.f32 {c58_reg}, 3',
        f'  %fov.r207 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {cb_h}, i32 207)',
        '  %fov.gp = extractvalue %dx.types.CBufRet.i32 %fov.r207, 0',
        '  %fov.rad = extractvalue %dx.types.CBufRet.i32 %fov.r207, 1',
        '  %fov.ctl = extractvalue %dx.types.CBufRet.i32 %fov.r207, 2',
        '  %fov.w_raw = extractvalue %dx.types.CBufRet.i32 %fov.r207, 3',
        '  %fov.tag = and i32 %fov.ctl, -256',
        f'  %fov.tag_ok = icmp eq i32 %fov.tag, {frt.s32(frt.TAG_HI24)}',
        '  %fov.raw_mode = and i32 %fov.ctl, 255',
        '  %fov.mode = select i1 %fov.tag_ok, i32 %fov.raw_mode, i32 0',
        '  %fov.w_ctl = select i1 %fov.tag_ok, i32 %fov.w_raw, i32 0',
        # Gate strictly on bit 24 (CyberpunkVR_FoveatedRtxdiSpatial=1) + fullres + interior 32x16 tile.
        '  %fov.sp_bit = and i32 %fov.w_ctl, 16777216',
        '  %fov.sp_en = icmp ne i32 %fov.sp_bit, 0',
        # Evaluate both 16x16 halves of the 32x16 threadgroup conservatively (min(d2_left16, d2_right16))
        # so Spatial CS never compacts a 16x16 half where downstream 16x16 Final Shading stays finer.
        f'  %fov.tx32 = and i32 {px_reg}, -32',
        f'  %fov.ty16 = and i32 {py_reg}, -16',
        '  %fov.cx_l = add i32 %fov.tx32, 8',
        '  %fov.cx_r = add i32 %fov.tx32, 24',
        '  %fov.cy = add i32 %fov.ty16, 8',
        '  %fov.cxl_f = sitofp i32 %fov.cx_l to float',
        '  %fov.cxr_f = sitofp i32 %fov.cx_r to float',
        '  %fov.cyf = sitofp i32 %fov.cy to float',
        '  %fov.u_l = fmul fast float %fov.cxl_f, %fov.inv_w',
        '  %fov.u_r = fmul fast float %fov.cxr_f, %fov.inv_w',
        '  %fov.v = fmul fast float %fov.cyf, %fov.inv_h',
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
        '  %fov.rfar_i = and i32 %fov.w_ctl, 65535',
        '  %fov.rfar_f = uitofp i32 %fov.rfar_i to float',
        f'  %fov.rfar = fmul fast float %fov.rfar_f, {inv_u16}',
        '  %fov.rin2 = fmul fast float %fov.rin, %fov.rin',
        '  %fov.rout2 = fmul fast float %fov.rout, %fov.rout',
        '  %fov.rfar2 = fmul fast float %fov.rfar, %fov.rfar',
        '  %fov.du_l = fsub fast float %fov.u_l, %fov.gu',
        '  %fov.du_r = fsub fast float %fov.u_r, %fov.gu',
        '  %fov.dv = fsub fast float %fov.v, %fov.gv',
        '  %fov.du_l2 = fmul fast float %fov.du_l, %fov.du_l',
        '  %fov.du_r2 = fmul fast float %fov.du_r, %fov.du_r',
        '  %fov.l_closer = fcmp fast olt float %fov.du_l2, %fov.du_r2',
        '  %fov.du2 = select i1 %fov.l_closer, float %fov.du_l2, float %fov.du_r2',
        '  %fov.dv2 = fmul fast float %fov.dv, %fov.dv',
        '  %fov.d2 = fadd fast float %fov.du2, %fov.dv2',
        '  %fov.mid = fcmp fast ogt float %fov.d2, %fov.rin2',
        '  %fov.out = fcmp fast ogt float %fov.d2, %fov.rout2',
        '  %fov.far = fcmp fast ogt float %fov.d2, %fov.rfar2',
        '  %fov.m1 = icmp eq i32 %fov.mode, 1',
        '  %fov.m2 = icmp uge i32 %fov.mode, 2',
        '  %fov.fm_s = lshr i32 %fov.w_ctl, 20',
        '  %fov.far_mode = and i32 %fov.fm_s, 15',
        '  %fov.want_4x2 = icmp eq i32 %fov.far_mode, 1',
        '  %fov.want_4x4 = icmp uge i32 %fov.far_mode, 2',
        f'  %fov.w32 = and i32 {wi_reg}, -32',
        f'  %fov.h16 = and i32 {hi_reg}, -16',
        f'  %fov.in_w32 = icmp ult i32 {px_reg}, %fov.w32',
        f'  %fov.in_h16 = icmp ult i32 {py_reg}, %fov.h16',
        '  %fov.in_tile = and i1 %fov.in_w32, %fov.in_h16',
        f'  %fov.can0 = and i1 %fov.in_tile, {is_fullres_reg}',
        '  %fov.can = and i1 %fov.can0, %fov.sp_en',
        '  %fov.m1_out = and i1 %fov.m1, %fov.out',
        '  %fov.m2_mid = and i1 %fov.m2, %fov.mid',
        '  %fov.m2_out = and i1 %fov.m2, %fov.out',
        '  %fov.m2_far = and i1 %fov.m2_out, %fov.far',
        '  %fov.do_4x4_r = and i1 %fov.m2_far, %fov.want_4x4',
        '  %fov.do_4x4 = and i1 %fov.do_4x4_r, %fov.can',
        '  %fov.do_4x2_r = and i1 %fov.m2_far, %fov.want_4x2',
        '  %fov.do_4x2 = and i1 %fov.do_4x2_r, %fov.can',
        '  %fov.any_far = or i1 %fov.do_4x4, %fov.do_4x2',
        '  %fov.not_far = xor i1 %fov.any_far, true',
        '  %fov.not_out = xor i1 %fov.out, true',
        '  %fov.m2_mid_only = and i1 %fov.m2_mid, %fov.not_out',
        '  %fov.do_2x1_raw = or i1 %fov.m1_out, %fov.m2_mid_only',
        '  %fov.do_2x1_c = and i1 %fov.do_2x1_raw, %fov.can',
        '  %fov.do_2x1 = and i1 %fov.do_2x1_c, %fov.not_far',
        '  %fov.do_2x2_c = and i1 %fov.m2_out, %fov.can',
        '  %fov.do_2x2 = and i1 %fov.do_2x2_c, %fov.not_far',
        '  %fov.t1 = select i1 %fov.do_2x1, i32 1, i32 0',
        '  %fov.t2 = select i1 %fov.do_2x2, i32 2, i32 %fov.t1',
        '  %fov.t3 = select i1 %fov.do_4x2, i32 3, i32 %fov.t2',
        '  %fov.tier = select i1 %fov.do_4x4, i32 4, i32 %fov.t3',
        '  %fov.do_dup = icmp ne i32 %fov.tier, 0',
        # Whole-warp exit on (32,16,1): each warp is one full row ly = py & 15!
        #   tier 1 -> ly >= 8; tier 2 -> ly >= 4; tier 3 -> ly >= 2; tier 4 -> ly >= 1.
        f'  %fov.ly = and i32 {py_reg}, 15',
        '  %fov.keep_rows = lshr i32 16, %fov.tier',
        '  %fov.retire_row = icmp uge i32 %fov.ly, %fov.keep_rows',
        '  %fov.skip_warp = and i1 %fov.do_dup, %fov.retire_row',
        '  br i1 %fov.skip_warp, label %fov.early_ret, label %fov.bb0_cont',
        '',
        'fov.bb0_cont:',
        f'  %fov.lx = and i32 {px_reg}, 31',
        # Tier 1 & 2 X: tx32 + ((lx & 15) << 1)
        '  %fov.lx15 = and i32 %fov.lx, 15',
        '  %fov.lx15_2 = shl nuw nsw i32 %fov.lx15, 1',
        '  %fov.px_2x = add i32 %fov.tx32, %fov.lx15_2',
        '  %fov.lx_hi4 = lshr i32 %fov.lx, 4',
        '  %fov.ly_2 = shl nuw nsw i32 %fov.ly, 1',
        '  %fov.row_2x1 = or i32 %fov.ly_2, %fov.lx_hi4',
        '  %fov.py_2x1 = add i32 %fov.ty16, %fov.row_2x1',
        '  %fov.row_2x2 = shl nuw nsw i32 %fov.row_2x1, 1',
        '  %fov.py_2x2 = add i32 %fov.ty16, %fov.row_2x2',
        # Tier 3 & 4 X: tx32 + ((lx & 7) << 2)
        '  %fov.lx7 = and i32 %fov.lx, 7',
        '  %fov.lx7_4 = shl nuw nsw i32 %fov.lx7, 2',
        '  %fov.px_4x = add i32 %fov.tx32, %fov.lx7_4',
        '  %fov.lx_hi3 = lshr i32 %fov.lx, 3',
        '  %fov.ly_4 = shl nuw nsw i32 %fov.ly, 2',
        '  %fov.row_4x2_a = or i32 %fov.ly_4, %fov.lx_hi3',
        '  %fov.row_4x2 = shl nuw nsw i32 %fov.row_4x2_a, 1',
        '  %fov.py_4x2 = add i32 %fov.ty16, %fov.row_4x2',
        '  %fov.row_4x4 = shl nuw nsw i32 %fov.lx_hi3, 2',
        '  %fov.py_4x4 = add i32 %fov.ty16, %fov.row_4x4',
        # Select effective coordinates (tier 0 -> exact native px_reg, py_reg)
        '  %fov.is_4x = icmp uge i32 %fov.tier, 3',
        f'  %fov.px_a = select i1 %fov.do_dup, i32 %fov.px_2x, i32 {px_reg}',
        '  %fov.px_eff = select i1 %fov.is_4x, i32 %fov.px_4x, i32 %fov.px_a',
        f'  %fov.py_s1 = select i1 %fov.do_2x1, i32 %fov.py_2x1, i32 {py_reg}',
        '  %fov.py_s2 = select i1 %fov.do_2x2, i32 %fov.py_2x2, i32 %fov.py_s1',
        '  %fov.py_s3 = select i1 %fov.do_4x2, i32 %fov.py_4x2, i32 %fov.py_s2',
        '  %fov.py_eff = select i1 %fov.do_4x4, i32 %fov.py_4x4, i32 %fov.py_s3',
    ]

    split_marker = eval_lines[-1]
    new_bb0 = bb0[:-len(br_line)] + '\n'.join(eval_lines) + '\n' + br_line
    fn = new_bb0 + fn[len(bb0):]

    split_pos = fn.index(split_marker) + len(split_marker)
    head, tail = fn[:split_pos], fn[split_pos:]
    tail = fpt.rewrite_phi_preds(tail, '%0', '%fov.bb0_cont')
    tail, n_px = re.subn(rf'{re.escape(px_reg)}(?!\d)', '%fov.px_eff', tail)
    tail, n_py = re.subn(rf'{re.escape(py_reg)}(?!\d)', '%fov.py_eff', tail)
    fn = head + tail

    assert fn.endswith('\n}'), f'{shader_hash}: unexpected function end'
    fn = fn[:-2] + '\n\nfov.early_ret:\n  ret void\n}'

    # 1. Replicate 6-store lightReservoirs (u2) group across 16x16-tiled (dy << 4) | dx.
    res_pat = re.compile(
        rf'((?:  call void @dx\.op\.rawBufferStore\.(?:i32|f32)\(i32 140, %dx\.types\.Handle {re.escape(u2_h)}, i32 (%\d+),[^\n]+\n){{6}})'
    )
    res_matches = list(res_pat.finditer(fn))
    if len(res_matches) != 1:
        raise ValueError(f'{shader_hash}: expected 1 lightReservoirs 6-store group, got {len(res_matches)}')
    for g_idx in range(len(res_matches) - 1, -1, -1):
        m = res_matches[g_idx]
        g_start, g_end = m.start(), m.end()
        orig_label = fpt.enclosing_block_label(fn, g_start)
        stores_block = m.group(1)
        idx_reg = m.group(2)
        p = f'fov.res{g_idx}'
        shifted = frt.replace_exact(
            stores_block,
            f'%dx.types.Handle {u2_h}, i32 {idx_reg},',
            f'%dx.types.Handle {u2_h}, i32 %{p}.idx,',
            count=6,
        )
        body_ir = (
            f'  %{p}.dy16 = shl nuw nsw i32 %{p}.dy, 4\n'
            + f'  %{p}.off = or i32 %{p}.dy16, %{p}.dx\n'
            + f'  %{p}.idx = add i32 {idx_reg}, %{p}.off\n'
            + shifted
        )
        fn = fn[:g_start] + fpt.emit_1d_dup_loop(p, stores_block, body_ir) + fn[g_end:]
        fn = fpt.rewrite_phi_preds(fn, orig_label, f'%{p}.done')

    # 2. Replicate brdfFactor (u11) textureStore.f32 across (px_eff + dx, py_eff + dy).
    ts_pat = re.compile(
        rf'  call void @dx\.op\.textureStore\.f32\(i32 67, %dx\.types\.Handle {re.escape(u11_h)}, i32 {re.escape(full_x_reg)}, i32 %fov\.py_eff,([^\n]+)\)\n'
    )
    ts_matches = list(ts_pat.finditer(fn))
    if len(ts_matches) != 1:
        raise ValueError(f'{shader_hash}: expected 1 brdfFactor textureStore, got {len(ts_matches)}')
    for g_idx in range(len(ts_matches) - 1, -1, -1):
        m = ts_matches[g_idx]
        g_start, g_end = m.start(), m.end()
        orig_label = fpt.enclosing_block_label(fn, g_start)
        orig_text = m.group(0)
        rest = m.group(1)
        p = f'fov.ts{g_idx}'
        body_ir = (
            f'  %{p}.tx = add i32 %fov.px_eff, %{p}.dx\n'
            + f'  %{p}.ty = add i32 %fov.py_eff, %{p}.dy\n'
            + f'  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle {u11_h}, i32 %{p}.tx, i32 %{p}.ty,{rest})\n'
        )
        fn = fn[:g_start] + fpt.emit_1d_dup_loop(p, orig_text, body_ir) + fn[g_end:]
        fn = fpt.rewrite_phi_preds(fn, orig_label, f'%{p}.done')

    # 3. On compacted sky early-exit (depth == 0.0), clear sibling lightReservoirs + brdfFactor
    # so foreground siblings and spatial/temporal taps never read stale history.
    m_sky = re.search(
        r'(  %\d+ = extractvalue %dx\.types\.ResRet\.f32 %\d+, 0\n'
        r'  (%\d+) = fcmp fast oeq float %\d+, 0\.000000e\+00\n)'
        r'  br i1 \2, label (%\d+), label (%\d+)\n',
        fn,
    )
    if not m_sky:
        raise ValueError(f'{shader_hash}: missing sky depth == 0.0 branch')
    sky_cond, ret_lbl, cont_lbl = m_sky.group(2), m_sky.group(3), m_sky.group(4)
    fn = frt.replace_exact(
        fn,
        m_sky.group(0),
        f'{m_sky.group(1)}  br i1 {sky_cond}, label %fov.sky_chk, label {cont_lbl}\n',
    )
    early_ret_anchor = '\nfov.early_ret:\n  ret void\n}'
    assert fn.endswith(early_ret_anchor), f'{shader_hash}: missing fov.early_ret anchor'
    sky_blocks = [
        '',
        'fov.sky_chk:',
        f'  br i1 %fov.do_dup, label %fov.sky_pre, label {ret_lbl}',
        '',
        'fov.sky_pre:',
        *frtx.emit_empty_reservoir_base_idx(cb_h, 96, 3),
        '  %fov.sky.is4 = icmp uge i32 %fov.tier, 3',
        '  %fov.sky.xsh = select i1 %fov.sky.is4, i32 2, i32 1',
        '  %fov.sky.xmsk = select i1 %fov.sky.is4, i32 3, i32 1',
        '  %fov.sky.cnt = shl i32 1, %fov.tier',
        '  br label %fov.sky_loop',
        '',
        'fov.sky_loop:',
        '  %fov.sky.k = phi i32 [ 0, %fov.sky_pre ], [ %fov.sky.kn, %fov.sky_loop ]',
        '  %fov.sky.dx = and i32 %fov.sky.k, %fov.sky.xmsk',
        '  %fov.sky.dy = lshr i32 %fov.sky.k, %fov.sky.xsh',
        '  %fov.sky.dy16 = shl nuw nsw i32 %fov.sky.dy, 4',
        '  %fov.sky.off = or i32 %fov.sky.dy16, %fov.sky.dx',
        '  %fov.sky.idx = add i32 %fov.sky.base, %fov.sky.off',
        *frtx.emit_empty_reservoir_stores(u2_h, '%fov.sky.idx'),
        '  %fov.sky.px = add i32 %fov.px_eff, %fov.sky.dx',
        '  %fov.sky.py = add i32 %fov.py_eff, %fov.sky.dy',
        f'  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle {u11_h}, i32 %fov.sky.px, i32 %fov.sky.py, i32 undef, float 1.000000e+00, float 1.000000e+00, float 1.000000e+00, float 1.000000e+00, i8 15)',
        '  %fov.sky.kn = add nuw nsw i32 %fov.sky.k, 1',
        '  %fov.sky.more = icmp ult i32 %fov.sky.kn, %fov.sky.cnt',
        f'  br i1 %fov.sky.more, label %fov.sky_loop, label {ret_lbl}',
    ]
    fn = fn[:-len(early_ret_anchor)] + '\n' + '\n'.join(sky_blocks) + '\n' + early_ret_anchor

    # Audit: zero unduplicated rawBufferStore or textureStore calls remain (normal + 1D dup + sky clear).
    total_rbs = len(re.findall(r'dx\.op\.rawBufferStore\.(?:i32|f32)\(', fn))
    total_ts = len(re.findall(r'dx\.op\.textureStore\.(?:f32|i32)\(', fn))
    if total_rbs != 18 or total_ts != 3:
        raise ValueError(f'{shader_hash}: store audit mismatch rbs={total_rbs} (exp 18), ts={total_ts} (exp 3)')

    return ir[:start] + fn + ir[end:], {'px': n_px, 'py': n_py, 'res': len(res_matches), 'ts': len(ts_matches)}


def assert_metadata_unchanged(orig: bytes, rebuilt: bytes, shader_hash: str) -> None:
    """Confirm SFI0 and PSV0 container metadata chunks did not change before replacing only DXIL."""
    old = {f: bytes(orig[s - 8:s + n]) for f, s, n in dc.parts(orig)}
    new = {f: bytes(rebuilt[s - 8:s + n]) for f, s, n in dc.parts(rebuilt)}
    for fourcc in (b'SFI0', b'PSV0'):
        if old.get(fourcc) != new.get(fourcc):
            raise RuntimeError(f'{shader_hash}: {fourcc.decode()} metadata chunk changed during reassembly')


def main() -> int:
    verify_32x16_remaps()
    ap = argparse.ArgumentParser(description='Generate foveated RTXDI Spatial Resampling compute twin(s).')
    ap.add_argument('--src-dir', type=Path, default=None, help='Optional directory of raw Patch 2.51 <hash>.dxil originals (defaults to reading from --cache)')
    ap.add_argument('--cache', type=Path, default=frtx.DEFAULT_CACHE)
    ap.add_argument('--out', type=Path, default=ROOT / 'src' / 'Shaders' / 'stereo_rt')
    ap.add_argument('--hashes', nargs='*', default=SPATIAL_HASHES)
    ap.add_argument('--dry-run', action='store_true')
    args = ap.parse_args()

    blobs = frtx.load_raw_sources(args.hashes, cache_path=args.cache, src_dir=args.src_dir)
    if not args.dry_run:
        args.out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='fov_rtxdi_sp_') as tmp:
        work = Path(tmp)
        for h in args.hashes:
            orig = blobs[h]
            ir = ham.disassemble(orig, work)
            patched_ir, st = patch_rtxdi_spatial_cs(ir, h)
            bc = ham.assemble(patched_ir, work)
            assert_metadata_unchanged(orig, bc, h)
            container = srt.replace_dxil(orig, bc)
            if dc.dxil_hash(container) != container[4:20]:
                raise RuntimeError(f'DXIL container hash mismatch for {h}')
            if not args.dry_run:
                dst = args.out / f'{h}.dxil'
                dst.write_bytes(container)
            print(f'{h}: OK ({len(orig)} -> {len(container)} B) px={st["px"]} py={st["py"]} res={st["res"]} ts={st["ts"]}')
    print(f'Successfully generated and validated {len(args.hashes)} foveated RTXDI spatial CS twin(s) in {args.out}')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
