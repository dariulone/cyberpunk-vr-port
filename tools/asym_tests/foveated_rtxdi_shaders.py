"""Layer eye-tracked whole-warp 2x1 / 2x2 / 4x2 / 4x4 foveation onto Cyberpunk 2077 2.51 RTXDI
DXR RayGen libraries (`rgs_shadow_main`) via the shared 3312 B -> 3328 B gCommonConstants (cb6[207]):

  9 Patch 2.51 RTXDI rgs_shadow_main DXR libraries (extracted from staticshader_final.cache, placed in src/Shaders/stereo_rt/):
    - Final Shading (ReGIR):          6600bf7e1ea1e2ba, 106c10f9211639f7
    - Fused Spatial + Final Shading:  02cf02edff5b627f, bd14339c4de5fc37
    - Fused Single-Pass Full RTXDI:   aaef94fc83c8cc9b, 10cd68c86b5af2a9
    - Initial Sampling + Visibility:  c2a6354090b3520e, 10c7179c03ed9f53
    - Spatial + Visibility + BRDF:    f387b0dca60b2195

Whole-warp block-aligned spatial compaction:
  * 2x1 (50%), 2x2 (75%), opt-in 4x2 (87.5%) aligned to 16x16 tiles; opt-in 4x4 (93.75%) aligned to 32x16 macro-tiles.
  * Guarded to non-checkerboard full-res dispatches (cb6[101].x == 0), full 16x16 / 32x16 interior tiles
    (px < (W & ~15) && py < (H & ~15)), and DispatchRaysDimensions.xy bounds; partial edge strips stay native 1x1.
  * Mode 0 (Off / no "FRT\\0" tag): bit-exact native.
  * Mode 1 (Balanced):    fovea 1x1, mid 1x1, outer 2x1 (50% whole-warp retirement).
  * Mode 2 (Performance): fovea 1x1, mid 2x1, outer 2x2 (75% retirement; optional far 4x2/4x4 via cb6[207].w).
  * Surviving threads replicate all per-pixel outputs cleanly with zero holes (and clear sibling reservoirs /
    brdfFactor / temporalSamplePositions on compacted sky early-exits so foreground siblings never read stale data):
      - 2D UAV textures (rtxdiOutputDiffuse, rtxdiOutputSpecular, restirLuminance,
        temporalSamplePositions, brdfFactor): (px_eff + dx, py_eff + dy).
      - Linear FallbackLightData buffer (py*W + px): +dy*W + dx.
      - 16x16-tiled RTXDI_PackedReservoir buffer (lightReservoirs): +((dy << 4) | dx).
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

DEFAULT_CACHE = fpt.DEFAULT_CACHE
load_from_cache = fpt.load_from_cache
load_raw_sources = fpt.load_raw_sources

RTXDI_HASHES = [
    '6600bf7e1ea1e2ba',  # ReGIR + Final Shading (2 traces)
    '106c10f9211639f7',  # ReGIR + Final Shading perm #2 (1 trace)
    '02cf02edff5b627f',  # Fused Spatial + Final Shading (2 traces)
    'bd14339c4de5fc37',  # Fused Spatial + Final Shading perm #2 (3 traces)
    'aaef94fc83c8cc9b',  # Single-Pass Fused Full RTXDI (4 traces)
    '10cd68c86b5af2a9',  # Single-Pass Fused Full RTXDI perm #2 (3 traces)
    'c2a6354090b3520e',  # Initial Sampling + Visibility (1 trace)
    '10c7179c03ed9f53',  # Initial Sampling + Visibility + Temporal (2 traces)
    'f387b0dca60b2195',  # Spatial + Visibility + BRDF Factor (1 trace)
]


def extract_rgs_shadow_span(ir: str) -> tuple[int, int]:
    m = re.search(r'define void @[^\n]*rgs_shadow_main[^\n]*\{.*?\n\}', ir, re.S)
    if not m:
        raise ValueError('Could not locate rgs_shadow_main function')
    return m.start(), m.end()


def duplicate_texture_stores(fn: str, full_x_reg: str, shader_hash: str) -> tuple[str, int]:
    """Duplicate every textureStore.(f32|i32) targeting (%fov.px_eff|%full_x_reg, %fov.py_eff) across 2x1..4x4."""
    x_alt = f'(?:%fov\\.px_eff|{re.escape(full_x_reg)})'
    store_pat = re.compile(
        r'(?:  %\d+ = call %dx\.types\.Handle @"dx\.op\.createHandleForLib\.class\.RWTexture2D[^\n]+\n)?'
        rf'  call void @dx\.op\.textureStore\.(f32|i32)\(i32 67, %dx\.types\.Handle (%\d+), i32 {x_alt}, i32 %fov\.py_eff,([^\n]+)\)\n'
    )
    matches = list(store_pat.finditer(fn))
    if not matches:
        return fn, 0

    groups: list[list[re.Match]] = []
    for m in matches:
        if groups and m.start() == groups[-1][-1].end():
            groups[-1].append(m)
        else:
            groups.append([m])

    for g_idx in range(len(groups) - 1, -1, -1):
        grp = groups[g_idx]
        g_start, g_end = grp[0].start(), grp[-1].end()
        orig_label = fpt.enclosing_block_label(fn, g_start)
        orig_text = fn[g_start:g_end]
        p = f'fov.ts{g_idx}'
        body_lines = [
            f'  %{p}.tx = add i32 %fov.px_eff, %{p}.dx',
            f'  %{p}.ty = add i32 %fov.py_eff, %{p}.dy',
        ]
        for m in grp:
            ty, h_reg, rest = m.group(1), m.group(2), m.group(3)
            body_lines.append(
                f'  call void @dx.op.textureStore.{ty}(i32 67, %dx.types.Handle {h_reg}, i32 %{p}.tx, i32 %{p}.ty,{rest})'
            )
        replacement = fpt.emit_1d_dup_loop(p, orig_text, '\n'.join(body_lines) + '\n')
        fn = fn[:g_start] + replacement + fn[g_end:]
        fn = fpt.rewrite_phi_preds(fn, orig_label, f'%{p}.done')

    return fn, len(matches)


def duplicate_fallback_stores(fn: str, wi_reg: str, shader_hash: str) -> tuple[str, int]:
    """Duplicate FallbackLightData linear rawBufferStore (%fov.lin_eff) across `dy * W + dx`."""
    pat = re.compile(
        r'(  (%\d+) = call %dx\.types\.Handle @"dx\.op\.createHandleForLib\.class\.RWStructuredBuffer<FallbackLightData>"[^\n]+\n)'
        r'(  call void @dx\.op\.rawBufferStore\.i32\(i32 140, %dx\.types\.Handle \2, i32 %fov\.lin_eff,([^\n]+)\)\n)'
    )
    matches = list(pat.finditer(fn))
    for g_idx in range(len(matches) - 1, -1, -1):
        m = matches[g_idx]
        g_start, g_end = m.start(), m.end()
        orig_label = fpt.enclosing_block_label(fn, g_start)
        orig_text = m.group(0)
        h_reg = m.group(2)
        rest = m.group(4)
        p = f'fov.fb{g_idx}'
        body_ir = (
            f'  %{p}.dyw = mul i32 %{p}.dy, {wi_reg}\n'
            + f'  %{p}.off = add i32 %{p}.dyw, %{p}.dx\n'
            + f'  %{p}.lin = add i32 %fov.lin_eff, %{p}.off\n'
            + f'  call void @dx.op.rawBufferStore.i32(i32 140, %dx.types.Handle {h_reg}, i32 %{p}.lin,{rest})\n'
        )
        replacement = fpt.emit_1d_dup_loop(p, orig_text, body_ir)
        fn = fn[:g_start] + replacement + fn[g_end:]
        fn = fpt.rewrite_phi_preds(fn, orig_label, f'%{p}.done')

    return fn, len(matches)


def duplicate_reservoir_stores(fn: str, shader_hash: str) -> tuple[str, int]:
    """Duplicate 16x16-tiled lightReservoirs (RTXDI_PackedReservoir) 6-store groups across `(dy << 4) | dx`."""
    m_glob = re.search(
        r'  (%\d+) = load %"class\.RWStructuredBuffer<RTXDI_PackedReservoir>", %"class\.RWStructuredBuffer<RTXDI_PackedReservoir>"\* @"\\01\?lightReservoirs@@',
        fn,
    )
    if not m_glob:
        return fn, 0
    lr_val = m_glob.group(1)
    handles = set(
        re.findall(
            rf'  (%\d+) = call %dx\.types\.Handle @"dx\.op\.createHandleForLib\.class\.RWStructuredBuffer<RTXDI_PackedReservoir>"\(i32 160, %"class\.RWStructuredBuffer<RTXDI_PackedReservoir>" {re.escape(lr_val)}\)',
            fn,
        )
    )
    write_handles = {
        h for h in handles
        if re.search(rf'dx\.op\.rawBufferStore\.(?:i32|f32)\(i32 140, %dx\.types\.Handle {re.escape(h)},', fn)
    }
    if not write_handles:
        return fn, 0

    h_alt = '|'.join(re.escape(h) for h in sorted(write_handles))
    pat = re.compile(
        rf'((?:  call void @dx\.op\.rawBufferStore\.(?:i32|f32)\(i32 140, %dx\.types\.Handle ({h_alt}), i32 (%\d+),[^\n]+\n){{6}})'
    )
    matches = list(pat.finditer(fn))
    if not matches:
        raise ValueError(f'{shader_hash}: found lightReservoirs write handle(s) {write_handles} but 0 6-store groups')

    for g_idx in range(len(matches) - 1, -1, -1):
        m = matches[g_idx]
        g_start, g_end = m.start(), m.end()
        orig_label = fpt.enclosing_block_label(fn, g_start)
        stores_block = m.group(1)
        m_first = re.search(
            r'rawBufferStore\.(?:i32|f32)\(i32 140, %dx\.types\.Handle (%\d+), i32 (%\d+),',
            stores_block,
        )
        assert m_first is not None
        h_reg, idx_reg = m_first.group(1), m_first.group(2)
        p = f'fov.res{g_idx}'
        shifted = frt.replace_exact(
            stores_block,
            f'%dx.types.Handle {h_reg}, i32 {idx_reg},',
            f'%dx.types.Handle {h_reg}, i32 %{p}.idx,',
            count=6,
        )
        body_ir = (
            f'  %{p}.dy16 = shl nuw nsw i32 %{p}.dy, 4\n'
            + f'  %{p}.off = or i32 %{p}.dy16, %{p}.dx\n'
            + f'  %{p}.idx = add i32 {idx_reg}, %{p}.off\n'
            + shifted
        )
        replacement = fpt.emit_1d_dup_loop(p, stores_block, body_ir)
        fn = fn[:g_start] + replacement + fn[g_end:]
        fn = fpt.rewrite_phi_preds(fn, orig_label, f'%{p}.done')

    return fn, len(matches)


def emit_empty_reservoir_base_idx(cb_h: str, out_buf_row: int, out_buf_comp: int) -> list[str]:
    """Emit tiled `lightReservoirs` base element index for `(%fov.px_eff, %fov.py_eff)`."""
    return [
        f'  %fov.sky.cbuf = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {cb_h}, i32 {out_buf_row})',
        f'  %fov.sky.obi = extractvalue %dx.types.CBufRet.i32 %fov.sky.cbuf, {out_buf_comp}',
        f'  %fov.sky.c101 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {cb_h}, i32 101)',
        '  %fov.sky.ap = extractvalue %dx.types.CBufRet.i32 %fov.sky.c101, 3',
        '  %fov.sky.rp = extractvalue %dx.types.CBufRet.i32 %fov.sky.c101, 2',
        '  %fov.sky.tx = lshr i32 %fov.px_eff, 4',
        '  %fov.sky.ty = lshr i32 %fov.py_eff, 4',
        '  %fov.sky.lx = and i32 %fov.px_eff, 15',
        '  %fov.sky.ly4 = shl i32 %fov.py_eff, 4',
        '  %fov.sky.lym = and i32 %fov.sky.ly4, 240',
        '  %fov.sky.tx8 = shl i32 %fov.sky.tx, 8',
        '  %fov.sky.to0 = or i32 %fov.sky.tx8, %fov.sky.lx',
        '  %fov.sky.to1 = or i32 %fov.sky.to0, %fov.sky.lym',
        '  %fov.sky.aoff = mul i32 %fov.sky.ap, %fov.sky.obi',
        '  %fov.sky.roff = mul i32 %fov.sky.rp, %fov.sky.ty',
        '  %fov.sky.b0 = add i32 %fov.sky.to1, %fov.sky.aoff',
        '  %fov.sky.base = add i32 %fov.sky.b0, %fov.sky.roff',
    ]


def emit_empty_reservoir_stores(lr_handle: str, idx_reg: str) -> list[str]:
    """Store an empty all-zero `RTXDI_PackedReservoir` (lightData=0, weightSum=0) at `idx_reg`."""
    return [
        f'  call void @dx.op.rawBufferStore.i32(i32 140, %dx.types.Handle {lr_handle}, i32 {idx_reg}, i32 0, i32 0, i32 undef, i32 undef, i32 undef, i8 1, i32 4)',
        f'  call void @dx.op.rawBufferStore.i32(i32 140, %dx.types.Handle {lr_handle}, i32 {idx_reg}, i32 4, i32 0, i32 undef, i32 undef, i32 undef, i8 1, i32 4)',
        f'  call void @dx.op.rawBufferStore.i32(i32 140, %dx.types.Handle {lr_handle}, i32 {idx_reg}, i32 8, i32 0, i32 undef, i32 undef, i32 undef, i8 1, i32 4)',
        f'  call void @dx.op.rawBufferStore.i32(i32 140, %dx.types.Handle {lr_handle}, i32 {idx_reg}, i32 12, i32 0, i32 undef, i32 undef, i32 undef, i8 1, i32 4)',
        f'  call void @dx.op.rawBufferStore.f32(i32 140, %dx.types.Handle {lr_handle}, i32 {idx_reg}, i32 16, float 0.000000e+00, float undef, float undef, float undef, i8 1, i32 4)',
        f'  call void @dx.op.rawBufferStore.f32(i32 140, %dx.types.Handle {lr_handle}, i32 {idx_reg}, i32 20, float 0.000000e+00, float undef, float undef, float undef, i8 1, i32 4)',
    ]


def rewrite_phi_preds_in_block(fn: str, target_label: str, old_pred: str, new_pred: str) -> str:
    """Update phi incoming edges referencing `old_pred` strictly inside basic block `target_label`."""
    assert target_label.startswith('%'), f'expected %label, got {target_label}'
    name = target_label[1:]
    if name.isdigit():
        hdr_pat = rf'(?m)^; <label>:{re.escape(name)}[^\n]*\n(.*?)(?=\n; <label>:|\n[A-Za-z0-9_.]+:|\n\}})'
    else:
        hdr_pat = rf'(?m)^{re.escape(name)}:[^\n]*\n(.*?)(?=\n; <label>:|\n[A-Za-z0-9_.]+:|\n\}})'
    m = re.search(hdr_pat, fn, re.S)
    if not m:
        raise ValueError(f'Could not locate block {target_label} for scoped phi rewrite')
    blk = m.group(1)
    updated = re.sub(rf'(\[ [^\]\n]+, ){re.escape(old_pred)}( \])', rf'\1{new_pred}\2', blk)
    return fn[:m.start(1)] + updated + fn[m.end(1):]


def patch_sky_early_exit(fn: str, cb_h: str, wi_reg: str, shader_hash: str) -> tuple[str, int]:
    """On compacted sky anchors (depth == 0.0), clear sibling persistent outputs (`lightReservoirs`,
    `brdfFactor`, `temporalSamplePositions`, `restirLuminance`, and `fallbackLightBuffer`) across all 9
    RTXDI RayGens so foreground siblings on sky silhouettes never read stale temporal history.
    Returns `(patched_fn, added_texture_store_count)`."""
    early_ret_anchor = '\nfov.early_ret:\n  ret void\n}'
    assert fn.endswith(early_ret_anchor), f'{shader_hash}: missing fov.early_ret anchor'

    if shader_hash in ('c2a6354090b3520e', 'f387b0dca60b2195'):
        m_lr = re.search(
            r'  (%\d+) = load %"class\.RWStructuredBuffer<RTXDI_PackedReservoir>", %"class\.RWStructuredBuffer<RTXDI_PackedReservoir>"\* @"\\01\?lightReservoirs@@',
            fn,
        )
        if not m_lr:
            raise ValueError(f'{shader_hash}: missing lightReservoirs load for sky clear')
        lr_val = m_lr.group(1)

        m_sky = re.search(
            r'(  %\d+ = extractvalue %dx\.types\.ResRet\.f32 %\d+, 0\n'
            r'  (%\d+) = fcmp fast oeq float %\d+, 0\.000000e\+00\n)'
            r'  br i1 \2, label (%\d+), label (%\d+)\n',
            fn,
        )
        if not m_sky:
            raise ValueError(f'{shader_hash}: missing sky depth == 0.0 branch')
        cond_reg, ret_lbl, cont_lbl = m_sky.group(2), m_sky.group(3), m_sky.group(4)
        old_sky = m_sky.group(0)
        new_sky = f'{m_sky.group(1)}  br i1 {cond_reg}, label %fov.sky_chk, label {cont_lbl}\n'
        fn = frt.replace_exact(fn, old_sky, new_sky)

        # c2a6354090b3520e (Initial Sampling) writes cb6[95].z; f387b0dca60b2195 (Spatial+Vis+BRDF) writes cb6[96].w + brdfFactor.
        if shader_hash == 'c2a6354090b3520e':
            out_row, out_comp = 95, 2
            brdf_val = None
        else:
            out_row, out_comp = 96, 3
            m_bf = re.search(
                r'  (%\d+) = load %"class\.RWTexture2D<vector<float, 2> >", %"class\.RWTexture2D<vector<float, 2> >"\* @"\\01\?brdfFactor@@',
                fn,
            )
            if not m_bf:
                raise ValueError(f'{shader_hash}: missing brdfFactor load for sky clear')
            brdf_val = m_bf.group(1)

        pre_lines = [
            '',
            'fov.sky_chk:',
            f'  br i1 %fov.do_dup, label %fov.sky_pre, label {ret_lbl}',
            '',
            'fov.sky_pre:',
            *emit_empty_reservoir_base_idx(cb_h, out_row, out_comp),
            f'  %fov.sky.lrh = call %dx.types.Handle @"dx.op.createHandleForLib.class.RWStructuredBuffer<RTXDI_PackedReservoir>"(i32 160, %"class.RWStructuredBuffer<RTXDI_PackedReservoir>" {lr_val})',
        ]
        if brdf_val is not None:
            pre_lines.append(
                f'  %fov.sky.bfh = call %dx.types.Handle @"dx.op.createHandleForLib.class.RWTexture2D<vector<float, 2> >"(i32 160, %"class.RWTexture2D<vector<float, 2> >" {brdf_val})'
            )
        pre_lines.extend([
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
            *emit_empty_reservoir_stores('%fov.sky.lrh', '%fov.sky.idx'),
        ])
        added_ts = 0
        if brdf_val is not None:
            pre_lines.extend([
                '  %fov.sky.px = add i32 %fov.px_eff, %fov.sky.dx',
                '  %fov.sky.py = add i32 %fov.py_eff, %fov.sky.dy',
                '  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %fov.sky.bfh, i32 %fov.sky.px, i32 %fov.sky.py, i32 undef, float 1.000000e+00, float 1.000000e+00, float 1.000000e+00, float 1.000000e+00, i8 15)',
            ])
            added_ts = 1
        pre_lines.extend([
            '  %fov.sky.kn = add nuw nsw i32 %fov.sky.k, 1',
            '  %fov.sky.more = icmp ult i32 %fov.sky.kn, %fov.sky.cnt',
            f'  br i1 %fov.sky.more, label %fov.sky_loop, label {ret_lbl}',
        ])
        fn = fn[:-len(early_ret_anchor)] + '\n' + '\n'.join(pre_lines) + '\n' + early_ret_anchor
        return fn, added_ts

    if shader_hash == '10c7179c03ed9f53':
        # 10c7179c03ed9f53: already zeroes lightReservoirs on depth == 0.0 via the merge block;
        # also write invalid (-1, -1) to temporalSamplePositions for compacted sky tiles when cb6[89].y != 0.
        m_tsp = re.search(
            r'  (%\d+) = load %"class\.RWTexture2D<vector<int, 2> >", %"class\.RWTexture2D<vector<int, 2> >"\* @"\\01\?temporalSamplePositions@@',
            fn,
        )
        if not m_tsp:
            raise ValueError(f'{shader_hash}: missing temporalSamplePositions load for sky clear')
        tsp_val = m_tsp.group(1)

        m_sky = re.search(
            r'(  %\d+ = fcmp une float %\d+, 0\.000000e\+00\n'
            r'  (%\d+) = and i1 %\d+, %\d+\n)'
            r'  br i1 \2, label (%\d+), label (%\d+)\n',
            fn,
        )
        if not m_sky:
            raise ValueError(f'{shader_hash}: missing depth != 0.0 branch')
        orig_lbl = fpt.enclosing_block_label(fn, m_sky.start())
        cond_reg, work_lbl, empty_lbl = m_sky.group(2), m_sky.group(3), m_sky.group(4)
        old_sky = m_sky.group(0)
        new_sky = f'{m_sky.group(1)}  br i1 {cond_reg}, label {work_lbl}, label %fov.sky_chk\n'
        fn = frt.replace_exact(fn, old_sky, new_sky)
        fn = rewrite_phi_preds_in_block(fn, empty_lbl, orig_lbl, '%fov.sky_done')

        blocks = [
            '',
            'fov.sky_chk:',
            '  br i1 %fov.do_dup, label %fov.sky_cb, label %fov.sky_done',
            '',
            'fov.sky_cb:',
            f'  %fov.sky.c89 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {cb_h}, i32 89)',
            '  %fov.sky.tflag = extractvalue %dx.types.CBufRet.i32 %fov.sky.c89, 1',
            '  %fov.sky.ten = icmp ne i32 %fov.sky.tflag, 0',
            '  br i1 %fov.sky.ten, label %fov.sky_pre, label %fov.sky_done',
            '',
            'fov.sky_pre:',
            f'  %fov.sky.tsph = call %dx.types.Handle @"dx.op.createHandleForLib.class.RWTexture2D<vector<int, 2> >"(i32 160, %"class.RWTexture2D<vector<int, 2> >" {tsp_val})',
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
            '  %fov.sky.px = add i32 %fov.px_eff, %fov.sky.dx',
            '  %fov.sky.py = add i32 %fov.py_eff, %fov.sky.dy',
            '  call void @dx.op.textureStore.i32(i32 67, %dx.types.Handle %fov.sky.tsph, i32 %fov.sky.px, i32 %fov.sky.py, i32 undef, i32 -1, i32 -1, i32 -1, i32 -1, i8 15)',
            '  %fov.sky.kn = add nuw nsw i32 %fov.sky.k, 1',
            '  %fov.sky.more = icmp ult i32 %fov.sky.kn, %fov.sky.cnt',
            '  br i1 %fov.sky.more, label %fov.sky_loop, label %fov.sky_done',
            '',
            'fov.sky_done:',
            f'  br label {empty_lbl}',
        ]
        fn = fn[:-len(early_ret_anchor)] + '\n' + '\n'.join(blocks) + '\n' + early_ret_anchor
        return fn, 1

    # Remaining 6 RTXDI RayGens all zero rtxdiOutputDiffuse/Specular at `fov.ts0` on sky early-exit and jump to ret:
    #   - Single-Pass Fused Full (aaef94fc, 10cd68c8): clear `lightReservoirs` (cb6[88].w) + `fallbackLightBuffer` (-1 if cb6[194].x != 0).
    #   - Final / Spatial+Final (6600bf7e, 106c10f9, 02cf02ed, bd14339c): clear `restirLuminance` (0, 0) + `fallbackLightBuffer` (-1 if cb6[194].x != 0).
    is_fused_full = shader_hash in ('aaef94fc83c8cc9b', '10cd68c86b5af2a9')
    if not (is_fused_full or shader_hash in ('6600bf7e1ea1e2ba', '106c10f9211639f7', '02cf02edff5b627f', 'bd14339c4de5fc37')):
        raise ValueError(f'{shader_hash}: unhandled RTXDI hash in patch_sky_early_exit')

    m_fb = re.search(
        r'  (%\d+) = load %"class\.RWStructuredBuffer<FallbackLightData>", '
        r'%"class\.RWStructuredBuffer<FallbackLightData>"\* @"\\01\?fallbackLightBuffer@@',
        fn,
    )
    if not m_fb:
        raise ValueError(f'{shader_hash}: missing fallbackLightBuffer load for sky clear')
    fb_val = m_fb.group(1)

    lr_val = None
    rl_val = None
    if is_fused_full:
        m_lr = re.search(
            r'  (%\d+) = load %"class\.RWStructuredBuffer<RTXDI_PackedReservoir>", '
            r'%"class\.RWStructuredBuffer<RTXDI_PackedReservoir>"\* @"\\01\?lightReservoirs@@',
            fn,
        )
        if not m_lr:
            raise ValueError(f'{shader_hash}: missing lightReservoirs load for sky clear')
        lr_val = m_lr.group(1)
    else:
        m_rl = re.search(
            r'  (%\d+) = load %"class\.RWTexture2D<vector<float, 2> >", '
            r'%"class\.RWTexture2D<vector<float, 2> >"\* @"\\01\?restirLuminance@@',
            fn,
        )
        if not m_rl:
            raise ValueError(f'{shader_hash}: missing restirLuminance load for sky clear')
        rl_val = m_rl.group(1)

    m_done = re.search(r'(fov\.ts0\.done:[^\n]*\n)  br label (%\d+)\n', fn)
    if not m_done:
        raise ValueError(f'{shader_hash}: missing fov.ts0.done -> br label on sky early-exit')
    ret_lbl = m_done.group(2)

    sky_lines = [
        m_done.group(1).rstrip('\n'),
        f'  br i1 %fov.do_dup, label %fov.sky_pre, label {ret_lbl}',
        '',
        'fov.sky_pre:',
        '  %fov.sky.is4 = icmp uge i32 %fov.tier, 3',
        '  %fov.sky.xsh = select i1 %fov.sky.is4, i32 2, i32 1',
        '  %fov.sky.xmsk = select i1 %fov.sky.is4, i32 3, i32 1',
        '  %fov.sky.cnt = shl i32 1, %fov.tier',
    ]
    if is_fused_full:
        sky_lines.extend([
            *emit_empty_reservoir_base_idx(cb_h, 88, 3),
            f'  %fov.sky.lrh = call %dx.types.Handle @"dx.op.createHandleForLib.class.RWStructuredBuffer<RTXDI_PackedReservoir>"(i32 160, %"class.RWStructuredBuffer<RTXDI_PackedReservoir>" {lr_val})',
            '  br label %fov.sky_loop',
            '',
            'fov.sky_loop:',
            '  %fov.sky.k = phi i32 [ 0, %fov.sky_pre ], [ %fov.sky.kn, %fov.sky_loop ]',
            '  %fov.sky.dx = and i32 %fov.sky.k, %fov.sky.xmsk',
            '  %fov.sky.dy = lshr i32 %fov.sky.k, %fov.sky.xsh',
            '  %fov.sky.dy16 = shl nuw nsw i32 %fov.sky.dy, 4',
            '  %fov.sky.off = or i32 %fov.sky.dy16, %fov.sky.dx',
            '  %fov.sky.idx = add i32 %fov.sky.base, %fov.sky.off',
            *emit_empty_reservoir_stores('%fov.sky.lrh', '%fov.sky.idx'),
            '  %fov.sky.kn = add nuw nsw i32 %fov.sky.k, 1',
            '  %fov.sky.more = icmp ult i32 %fov.sky.kn, %fov.sky.cnt',
            '  br i1 %fov.sky.more, label %fov.sky_loop, label %fov.sky_fb_chk',
        ])
        added_ts = 0
    else:
        sky_lines.extend([
            f'  %fov.sky.rlh = call %dx.types.Handle @"dx.op.createHandleForLib.class.RWTexture2D<vector<float, 2> >"(i32 160, %"class.RWTexture2D<vector<float, 2> >" {rl_val})',
            '  br label %fov.sky_loop',
            '',
            'fov.sky_loop:',
            '  %fov.sky.k = phi i32 [ 0, %fov.sky_pre ], [ %fov.sky.kn, %fov.sky_loop ]',
            '  %fov.sky.dx = and i32 %fov.sky.k, %fov.sky.xmsk',
            '  %fov.sky.dy = lshr i32 %fov.sky.k, %fov.sky.xsh',
            '  %fov.sky.px = add i32 %fov.px_eff, %fov.sky.dx',
            '  %fov.sky.py = add i32 %fov.py_eff, %fov.sky.dy',
            '  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %fov.sky.rlh, i32 %fov.sky.px, i32 %fov.sky.py, i32 undef, float 0.000000e+00, float 0.000000e+00, float 0.000000e+00, float 0.000000e+00, i8 15)',
            '  %fov.sky.kn = add nuw nsw i32 %fov.sky.k, 1',
            '  %fov.sky.more = icmp ult i32 %fov.sky.kn, %fov.sky.cnt',
            '  br i1 %fov.sky.more, label %fov.sky_loop, label %fov.sky_fb_chk',
        ])
        added_ts = 1

    sky_lines.extend([
        '',
        'fov.sky_fb_chk:',
        f'  %fov.sky.c194 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {cb_h}, i32 194)',
        '  %fov.sky.fben = extractvalue %dx.types.CBufRet.i32 %fov.sky.c194, 0',
        '  %fov.sky.do_fb = icmp ne i32 %fov.sky.fben, 0',
        f'  br i1 %fov.sky.do_fb, label %fov.sky_fb_pre, label {ret_lbl}',
        '',
        'fov.sky_fb_pre:',
        f'  %fov.sky.fbh = call %dx.types.Handle @"dx.op.createHandleForLib.class.RWStructuredBuffer<FallbackLightData>"(i32 160, %"class.RWStructuredBuffer<FallbackLightData>" {fb_val})',
        '  br label %fov.sky_fb_loop',
        '',
        'fov.sky_fb_loop:',
        '  %fov.sky.fk = phi i32 [ 0, %fov.sky_fb_pre ], [ %fov.sky.fkn, %fov.sky_fb_loop ]',
        '  %fov.sky.fdx = and i32 %fov.sky.fk, %fov.sky.xmsk',
        '  %fov.sky.fdy = lshr i32 %fov.sky.fk, %fov.sky.xsh',
        f'  %fov.sky.fdyw = mul i32 %fov.sky.fdy, {wi_reg}',
        '  %fov.sky.foff = add i32 %fov.sky.fdyw, %fov.sky.fdx',
        '  %fov.sky.flin = add i32 %fov.lin_eff, %fov.sky.foff',
        '  call void @dx.op.rawBufferStore.i32(i32 140, %dx.types.Handle %fov.sky.fbh, i32 %fov.sky.flin, i32 0, i32 -1, i32 undef, i32 undef, i32 undef, i8 1, i32 4)',
        '  %fov.sky.fkn = add nuw nsw i32 %fov.sky.fk, 1',
        '  %fov.sky.fmore = icmp ult i32 %fov.sky.fkn, %fov.sky.cnt',
        f'  br i1 %fov.sky.fmore, label %fov.sky_fb_loop, label {ret_lbl}',
    ])
    fn = fn[:m_done.start()] + '\n'.join(sky_lines) + '\n' + fn[m_done.end():]
    return fn, added_ts


def patch_rgs_shadow_main(ir: str, shader_hash: str) -> tuple[str, dict]:
    """Patch one RTXDI rgs_shadow_main DXR library with whole-warp 2x1 / 2x2 / 4x2 / 4x4 foveation."""
    ir = frt.grow_cb6_3300_to_3328(ir, 'gCommonConstants')
    ir = fpt.ensure_dispatch_rays_dims_decl(ir)
    start, end = extract_rgs_shadow_span(ir)
    fn = ir[start:end]

    m0 = re.search(r'define void [^\n]*\{.*?(?=\n; <label>:)', fn, re.S)
    if not m0:
        raise ValueError(f'{shader_hash}: missing bb %0')
    bb0 = m0.group(0)

    m_cb = re.search(r'  (%\d+) = call %dx\.types\.Handle @dx\.op\.createHandleForLib\.gCommonConstants\(', bb0)
    m_c58 = re.search(r'  (%\d+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle %\d+, i32 58\)', bb0)
    m_dx = re.search(r'  (%\d+) = call i32 @dx\.op\.dispatchRaysIndex\.i32\(i32 145, i8 0\)', bb0)
    m_dy = re.search(r'  (%\d+) = call i32 @dx\.op\.dispatchRaysIndex\.i32\(i32 145, i8 1\)', bb0)
    m_c101 = re.search(
        r'  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle %\d+, i32 101\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \1, 0\n'
        r'  (%\d+) = icmp eq i32 \2, 0\n'
        r'  br i1 \3, label (%\d+), label (%\d+)\n',
        bb0,
    )
    if not (m_cb and m_c58 and m_dx and m_dy and m_c101):
        raise ValueError(f'{shader_hash}: missing expected bb %0 prologue anchors')

    cb_h = m_cb.group(1)
    c58_reg = m_c58.group(1)
    px_reg = m_dx.group(1)
    py_reg = m_dy.group(1)
    is_fullres_reg = m_c101.group(3)
    full_lbl = m_c101.group(4)
    chk_lbl = m_c101.group(5)

    # Extract W_i and H_i already converted in bb %0 from c58.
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

    # Optional linear index (%py * W + %px) in bb %0 for FallbackLightData.
    m_lin = re.search(
        rf'  (%\d+) = mul i32 (?:{re.escape(py_reg)}, {re.escape(wi_reg)}|{re.escape(wi_reg)}, {re.escape(py_reg)})\n'
        rf'  (%\d+) = add i32 \1, {re.escape(px_reg)}\n',
        bb0,
    )
    lin_reg = m_lin.group(2) if m_lin else None

    # Find the full_x phi in full_lbl: `%full_x = phi i32 [ %chk_x, %chk_lbl ], [ %px_reg, %0 ]`
    m_full_phi = re.search(
        rf'  (%\d+) = phi i32 \[ %\d+, {re.escape(chk_lbl)} \], \[ {re.escape(px_reg)}, %0 \]',
        fn,
    )
    if not m_full_phi:
        raise ValueError(f'{shader_hash}: missing expected checkerboard phi in {full_lbl}')
    full_x_reg = m_full_phi.group(1)

    # Confirm no other unexpected uses of %px_reg or %py_reg in bb %0 besides the optional lin calculation.
    bb0_stripped = bb0.replace(m_dx.group(0), '').replace(m_dy.group(0), '')
    if m_lin:
        bb0_stripped = bb0_stripped.replace(m_lin.group(0), '')
    if re.search(rf'{re.escape(px_reg)}(?!\d)|{re.escape(py_reg)}(?!\d)', bb0_stripped):
        raise ValueError(f'{shader_hash}: unexpected use of px/py in bb %0')

    # Build whole-warp 16x16 2x1 / 2x2 prologue right before `br i1 %is_fullres`.
    br_line = f'  br i1 {is_fullres_reg}, label {full_lbl}, label {chk_lbl}\n'
    assert bb0.endswith(br_line), f'{shader_hash}: bb %0 does not end with expected checkerboard branch'

    eval_lines = [
        f'  %fov.inv_w = extractvalue %dx.types.CBufRet.f32 {c58_reg}, 2',
        f'  %fov.inv_h = extractvalue %dx.types.CBufRet.f32 {c58_reg}, 3',
        frt.emit_cb207_eval(cb_h, px_reg, py_reg, '%fov.inv_w', '%fov.inv_h', block_shift=4),
        '  %fov.m1_out = and i1 %fov.m1, %fov.out',
        '  %fov.m2_mid = and i1 %fov.m2, %fov.mid',
        '  %fov.m2_out = and i1 %fov.m2, %fov.out',
        f'  %fov.w16 = and i32 {wi_reg}, -16',
        f'  %fov.h16 = and i32 {hi_reg}, -16',
        f'  %fov.in_w16 = icmp ult i32 {px_reg}, %fov.w16',
        f'  %fov.in_h16 = icmp ult i32 {py_reg}, %fov.h16',
        '  %fov.in_16 = and i1 %fov.in_w16, %fov.in_h16',
        # Guard strictly to full-res non-checkerboard dispatches (cb6[101].x == 0).
        f'  %fov.can = and i1 %fov.in_16, {is_fullres_reg}',
    ]
    comp = fpt.emit_3ring_dxr_compaction(
        px_reg=px_reg,
        py_reg=py_reg,
        wi_reg=wi_reg,
        can_reg='%fov.can',
        far_shift=20,
        ret_label='%fov.early_ret',
        dx_reg=px_reg,
    )
    eval_lines.extend(comp)
    if lin_reg is not None:
        eval_lines.extend([
            f'  %fov.lin_mul = mul i32 %fov.py_eff, {wi_reg}',
            '  %fov.lin_eff = add i32 %fov.lin_mul, %fov.px_eff',
        ])

    split_marker = comp[-1] if lin_reg is None else '  %fov.lin_eff = add i32 %fov.lin_mul, %fov.px_eff'
    new_bb0 = bb0[:-len(br_line)] + '\n'.join(eval_lines) + '\n' + br_line
    fn = new_bb0 + fn[len(bb0):]

    # Remap all uses of px_reg, py_reg, and lin_reg after split_marker, and update %0 phi preds -> %fov.bb0_cont.
    split_pos = fn.index(split_marker) + len(split_marker)
    head, tail = fn[:split_pos], fn[split_pos:]
    tail = fpt.rewrite_phi_preds(tail, '%0', '%fov.bb0_cont')
    tail, n_px = re.subn(rf'{re.escape(px_reg)}(?!\d)', '%fov.px_eff', tail)
    tail, n_py = re.subn(rf'{re.escape(py_reg)}(?!\d)', '%fov.py_eff', tail)
    n_lin = 0
    if lin_reg is not None:
        tail, n_lin = re.subn(rf'{re.escape(lin_reg)}(?!\d)', '%fov.lin_eff', tail)
    fn = head + tail

    # Append dedicated whole-warp early-exit block before function closing brace.
    assert fn.endswith('\n}'), f'{shader_hash}: unexpected function end'
    fn = fn[:-2] + '\n\nfov.early_ret:\n  ret void\n}'

    # Duplicate every per-pixel output store group across 2x1 / 2x2 / 4x2 / 4x4.
    fn, n_ts = duplicate_texture_stores(fn, full_x_reg, shader_hash)
    fn, n_fb = duplicate_fallback_stores(fn, wi_reg, shader_hash)
    fn, n_res = duplicate_reservoir_stores(fn, shader_hash)

    if n_ts + n_fb + n_res == 0:
        raise ValueError(f'{shader_hash}: duplicated 0 stores!')

    # Clear sibling reservoirs / brdfFactor / temporalSamplePositions / restirLuminance / fallbackLightBuffer on sky exits.
    fn, sky_ts = patch_sky_early_exit(fn, cb_h, wi_reg, shader_hash)

    # Audit: confirm zero unduplicated textureStore calls remain anywhere in rgs_shadow_main.
    total_ts = len(re.findall(r'dx\.op\.textureStore\.(?:f32|i32)\(', fn))
    exp_ts = n_ts * 2 + sky_ts
    if total_ts != exp_ts:
        raise ValueError(f'{shader_hash}: expected {exp_ts} textureStore calls after 1D loop dup + sky clear, got {total_ts}')

    ir = ir[:start] + fn + ir[end:]
    stats = {
        'px_remaps': n_px,
        'py_remaps': n_py,
        'lin_remaps': n_lin,
        'tex_dups': n_ts,
        'fb_dups': n_fb,
        'res_dups': n_res,
        'sky_ts': sky_ts,
    }
    return ir, stats


def main() -> int:
    fpt.verify_dxr_remaps()
    ap = argparse.ArgumentParser(description='Generate foveated RTXDI DXR RayGen twins.')
    ap.add_argument('--src-dir', type=Path, default=None, help='Optional directory of raw Patch 2.51 <hash>.dxil originals')
    ap.add_argument('--cache', type=Path, default=DEFAULT_CACHE)
    ap.add_argument('--out', type=Path, default=ROOT / 'src' / 'Shaders' / 'stereo_rt')
    ap.add_argument('--hashes', nargs='*', default=RTXDI_HASHES)
    ap.add_argument('--dry-run', action='store_true')
    args = ap.parse_args()

    blobs = load_raw_sources(args.hashes, cache_path=args.cache, src_dir=args.src_dir)
    if not args.dry_run:
        args.out.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory(prefix='fov_rtxdi_') as tmp:
        work = Path(tmp)
        for h in args.hashes:
            orig = blobs[h]
            ir = ham.disassemble(orig, work)
            patched_ir, stats = patch_rgs_shadow_main(ir, h)
            bc = ham.assemble(patched_ir, work)
            fpt.assert_sfi0_unchanged(orig, bc, h)
            container = srt.replace_dxil(orig, bc)
            if dc.dxil_hash(container) != container[4:20]:
                raise RuntimeError(f'DXIL container hash mismatch for {h}')
            if not args.dry_run:
                dst = args.out / f'{h}.dxil'
                dst.write_bytes(container)
            print(
                f'{h}: OK ({len(orig)} -> {len(container)} B) '
                f'px={stats["px_remaps"]} py={stats["py_remaps"]} lin={stats["lin_remaps"]} '
                f'ts={stats["tex_dups"]} fb={stats["fb_dups"]} res={stats["res_dups"]} sky_ts={stats["sky_ts"]}'
            )
    print(f'Successfully generated and validated {len(args.hashes)} foveated RTXDI DXR twins in {args.out}')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
