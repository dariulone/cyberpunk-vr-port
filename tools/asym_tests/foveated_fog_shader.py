"""Layer barrier-safe eye-tracked whole-warp 2x1 / 2x2 XY froxel coarsening onto
Cyberpunk 2077 2.51 VolumetricFog scattering shaders (`3d42f3c938ca8f68` Raster,
`22bbb7b4da6f81fa` RT; cs_6_5, NumThreads=(4,4,4)) via unused SVolFogConstants cb6[32]
(bytes 512..527, 4th row of left-eye invProj, verified unread across all 800B fog shaders):

  cb6[32].x : packed left/mono gaze UV  (u_u16 | (v_u16 << 16)), 0..65535 -> [0, 1]
  cb6[32].y : packed right gaze UV      (u_u16 | (v_u16 << 16)), 0..65535 -> [0, 1]
  cb6[32].z : packed radial thresholds  (r_in_u16 | (r_out_u16 << 16)), 0..65535 -> [0, 1]
  cb6[32].w : (0x46564700 | ((phase & 3) << 4) | mode)   ("FVG\\0" | phase<<4 | mode)
              bits 0..3 = mode:
                0 = off (1x1 native)
                1 = Balanced    (2x1 XY outside r_out -> 50% whole-warp retirement)
                2 = Performance (2x1 XY in (r_in, r_out], 2x2 XY outside r_out -> 50% whole-warp
                                 retirement before WaveActiveBallot + 75% lane reduction after)
              bit 4 = phase_x (0 or 1): evaluated X lane within each 2-froxel horizontal pair
              bit 5 = phase_y (0 or 1): evaluated Y lane within each 2-froxel vertical pair (tier 2)
              Alternating (phase_x, phase_y) per frame cancels net temporal-blur advection drift
              under Cyberpunk's 95-96% temporal fog accumulation + symmetric spatial blur.

Threadgroup-uniform geometry (evaluated once at 4x4x4 group center `(4*gx+2, 4*gy+2)`):
  * Seam & edge guard: any group crossing `W_f/2` in EngineStereo or extending past `(W_f, H_f, D_f)`
    stays tier 0 (bit-exact 1x1).
  * Thread 0 (`flat == 0`) stays inside the same eye (`seam_ok`) and tile frustum plane init /
    `gDoBlur` / `u4` / `u5` append logic only depend on `(gx, gy, gz)`, `flat == 0`, and eye side.
  * Barrier & WaveActiveBallot safety:
      - All 64 lanes reach barrier #1 (after frustum plane init).
      - Tier >= 1: Warp 1 (`flat >= 32`) skips directly to barrier #2 (50% true whole-warp retirement),
        while Warp 0 (`flat < 32`) keeps all 32 lanes active across `WaveActiveBallot` fog-volume culling.
      - Tier == 2: Immediately after `WaveActiveBallot`, Warp 0 lanes 16..31 (`flat >= 16`) skip to
        barrier #2, while lanes 0..15 evaluate 16 (2x2x1) froxels across all 4 Z slices.
      - Both `textureStore.f32` exit paths duplicate `(tx^1, ty, tz)` for tier >= 1 and
        `(tx, ty^1, tz), (tx^1, ty^1, tz)` for tier == 2 -> exact 64/64 froxel coverage for every phase.
      - All 64 lanes reconverge at barrier #2 before Thread 0 checks `gDoBlur`.
"""
import argparse
import re
import struct
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / 'hidden_area_tests'))
import ham_shaders as ham  # noqa: E402
import dxil_container as dc  # noqa: E402

TAG_HI24 = 0x46564700  # "FVG\0"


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


def verify_4x4x4_remaps() -> None:
    """Exhaustively prove tier 1 (2x1x1) and tier 2 (2x2x1) remaps are bijective over 4x4x4 for all 4 phases."""
    for py in (0, 1):
        for px in (0, 1):
            seen1: set[tuple[int, int, int]] = set()
            for flat in range(32):
                lx, ly, lz = flat & 3, (flat >> 2) & 3, flat >> 4
                ex = ((lx & 1) << 1) | px
                ey = ly
                ez = (lz << 1) | ((lx >> 1) & 1)
                for x_out in (ex, ex ^ 1):
                    pt = (x_out, ey, ez)
                    assert 0 <= pt[0] < 4 and 0 <= pt[1] < 4 and 0 <= pt[2] < 4
                    assert pt not in seen1, f'tier 1 overlap at {pt} (px={px})'
                    seen1.add(pt)
            assert len(seen1) == 64

            seen2: set[tuple[int, int, int]] = set()
            for flat in range(16):
                lx, ly = flat & 3, (flat >> 2) & 3
                ex = ((lx & 1) << 1) | px
                ey = (((lx >> 1) & 1) << 1) | py
                ez = ly
                for y_out in (ey, ey ^ 1):
                    for x_out in (ex, ex ^ 1):
                        pt = (x_out, y_out, ez)
                        assert 0 <= pt[0] < 4 and 0 <= pt[1] < 4 and 0 <= pt[2] < 4
                        assert pt not in seen2, f'tier 2 overlap at {pt} (px={px}, py={py})'
                        seen2.add(pt)
            assert len(seen2) == 64


def patch_ir(ir: str) -> str:
    if '%fov.r32' in ir or '%fov.r50' in ir:
        raise ValueError('IR already has foveated VolumetricFog patch')

    # 1. Keep cb6 (%hostlayout.COM) at exact 800 bytes; pack live parameters into unused row 32.

    # 2. Detect CB handles (b6, b12, b0), thread/group IDs, barriers, ballot, and textureStore blocks.
    m_b6 = re.search(r'(?m)^  (%\d+) = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 2, i32 \d+, i32 6, i1 false\)', ir)
    m_b12 = re.search(r'(?m)^  (%\d+) = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 2, i32 \d+, i32 12, i1 false\)', ir)
    m_b0 = re.search(r'(?m)^  (%\d+) = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 2, i32 \d+, i32 0, i1 false\)', ir)
    m_ids = re.search(
        r'(?m)^  (%\d+) = call i32 @dx\.op\.threadId\.i32\(i32 93, i32 0\)[^\n]*\n'
        r'  (%\d+) = call i32 @dx\.op\.threadId\.i32\(i32 93, i32 1\)[^\n]*\n'
        r'  (%\d+) = call i32 @dx\.op\.threadId\.i32\(i32 93, i32 2\)[^\n]*\n'
        r'  (%\d+) = call i32 @dx\.op\.flattenedThreadIdInGroup\.i32\(i32 96\)[^\n]*\n'
        r'  (%\d+) = call i32 @dx\.op\.groupId\.i32\(i32 94, i32 0\)[^\n]*\n'
        r'  (%\d+) = call i32 @dx\.op\.groupId\.i32\(i32 94, i32 1\)[^\n]*\n'
        r'  (%\d+) = call i32 @dx\.op\.groupId\.i32\(i32 94, i32 2\)[^\n]*\n',
        ir,
    )
    if not (m_b6 and m_b12 and m_b0 and m_ids):
        raise ValueError('Missing expected CB handles or thread/group IDs')
    b6_h, b12_h, b0_h = m_b6.group(1), m_b12.group(1), m_b0.group(1)
    tx_reg, ty_reg, tz_reg, flat_reg, gx_reg, gy_reg, gz_reg = m_ids.groups()

    barriers = list(re.finditer(
        r'(?m)^; <label>:(\d+)[^\n]*\n  call void @dx\.op\.barrier\(i32 80, i32 9\)[^\n]*\n',
        ir,
    ))
    if len(barriers) != 2:
        raise ValueError(f'Expected 2 barrier(9) blocks, found {len(barriers)}')
    b1_lbl = barriers[0].group(1)
    b2_lbl = barriers[1].group(1)

    m_ballot = re.search(
        r'(?m)^; <label>:(\d+)[^\n]*\n(?:  [^\n]+\n){1,4}'
        r'  (%\d+) = call %dx\.types\.fouri32 @dx\.op\.waveActiveBallot\(i32 116, i1 %\d+\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.fouri32 \2, 0\n',
        ir,
    )
    if not m_ballot:
        raise ValueError('Could not locate WaveActiveBallot block')
    bal_lbl = m_ballot.group(1)

    # 3. Insert threadgroup-uniform cb6[32] decode + coordinate remap right after m_ids.
    inv_u16 = flt(1.0 / 65535.0)
    prelude = '\n'.join([
        f'  %fov.r32 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {b6_h}, i32 32)',
        '  %fov.gL = extractvalue %dx.types.CBufRet.i32 %fov.r32, 0',
        '  %fov.gR = extractvalue %dx.types.CBufRet.i32 %fov.r32, 1',
        '  %fov.rad = extractvalue %dx.types.CBufRet.i32 %fov.r32, 2',
        '  %fov.ctl = extractvalue %dx.types.CBufRet.i32 %fov.r32, 3',
        '  %fov.tag = and i32 %fov.ctl, -256',
        f'  %fov.tag_ok = icmp eq i32 %fov.tag, {s32(TAG_HI24)}',
        '  %fov.raw_mode = and i32 %fov.ctl, 15',
        '  %fov.px_s = lshr i32 %fov.ctl, 4',
        '  %fov.px = and i32 %fov.px_s, 1',
        '  %fov.py_s = lshr i32 %fov.ctl, 5',
        '  %fov.py = and i32 %fov.py_s, 1',
        '  %fov.mode = select i1 %fov.tag_ok, i32 %fov.raw_mode, i32 0',
        f'  %fov.c43 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {b12_h}, i32 43)',
        '  %fov.wf = extractvalue %dx.types.CBufRet.f32 %fov.c43, 1',
        '  %fov.hf = extractvalue %dx.types.CBufRet.f32 %fov.c43, 2',
        '  %fov.df = extractvalue %dx.types.CBufRet.f32 %fov.c43, 3',
        '  %fov.wi = fptoui float %fov.wf to i32',
        '  %fov.hi = fptoui float %fov.hf to i32',
        '  %fov.di = fptoui float %fov.df to i32',
        f'  %fov.st_r = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {b0_h}, i32 32)',
        '  %fov.st_v = extractvalue %dx.types.CBufRet.i32 %fov.st_r, 0',
        '  %fov.is_st = icmp ne i32 %fov.st_v, 0',
        f'  %fov.gx4 = shl nuw nsw i32 {gx_reg}, 2',
        f'  %fov.gy4 = shl nuw nsw i32 {gy_reg}, 2',
        f'  %fov.gz4 = shl nuw nsw i32 {gz_reg}, 2',
        '  %fov.gx_end = add i32 %fov.gx4, 4',
        '  %fov.gy_end = add i32 %fov.gy4, 4',
        '  %fov.gz_end = add i32 %fov.gz4, 4',
        '  %fov.in_w = icmp ule i32 %fov.gx_end, %fov.wi',
        '  %fov.in_h = icmp ule i32 %fov.gy_end, %fov.hi',
        '  %fov.in_d = icmp ule i32 %fov.gz_end, %fov.di',
        '  %fov.in_wh = and i1 %fov.in_w, %fov.in_h',
        '  %fov.in_whd = and i1 %fov.in_wh, %fov.in_d',
        '  %fov.half_w = lshr i32 %fov.wi, 1',
        '  %fov.in_l = icmp ule i32 %fov.gx_end, %fov.half_w',
        '  %fov.in_r = icmp uge i32 %fov.gx4, %fov.half_w',
        '  %fov.no_seam = or i1 %fov.in_l, %fov.in_r',
        '  %fov.seam_ok = select i1 %fov.is_st, i1 %fov.no_seam, i1 true',
        '  %fov.can = and i1 %fov.in_whd, %fov.seam_ok',
        '  %fov.use_r = and i1 %fov.is_st, %fov.in_r',
        '  %fov.wf_safe = call float @dx.op.binary.f32(i32 35, float %fov.wf, float 1.000000e+00)  ; FMax(a,b)',
        '  %fov.hf_safe = call float @dx.op.binary.f32(i32 35, float %fov.hf, float 1.000000e+00)  ; FMax(a,b)',
        '  %fov.cx_i = add i32 %fov.gx4, 2',
        '  %fov.cy_i = add i32 %fov.gy4, 2',
        '  %fov.cx_f = uitofp i32 %fov.cx_i to float',
        '  %fov.cy_f = uitofp i32 %fov.cy_i to float',
        '  %fov.u_sbs = fdiv fast float %fov.cx_f, %fov.wf_safe',
        '  %fov.v = fdiv fast float %fov.cy_f, %fov.hf_safe',
        '  %fov.u_2x = fmul fast float %fov.u_sbs, 2.000000e+00',
        '  %fov.u_r = fadd fast float %fov.u_2x, -1.000000e+00',
        '  %fov.u_st = select i1 %fov.use_r, float %fov.u_r, float %fov.u_2x',
        '  %fov.u = select i1 %fov.is_st, float %fov.u_st, float %fov.u_sbs',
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
        '  %fov.m2 = icmp uge i32 %fov.mode, 2',
        '  %fov.t_m1 = select i1 %fov.out, i32 1, i32 0',
        '  %fov.t_m2a = select i1 %fov.mid, i32 1, i32 0',
        '  %fov.t_m2 = select i1 %fov.out, i32 2, i32 %fov.t_m2a',
        '  %fov.ta = select i1 %fov.m1, i32 %fov.t_m1, i32 0',
        '  %fov.tb = select i1 %fov.m2, i32 %fov.t_m2, i32 %fov.ta',
        '  %fov.tier = select i1 %fov.can, i32 %fov.tb, i32 0',
        '  %fov.t0 = icmp eq i32 %fov.tier, 0',
        '  %fov.t_nz = icmp ne i32 %fov.tier, 0',
        '  %fov.t2 = icmp eq i32 %fov.tier, 2',
        f'  %fov.lx = and i32 {flat_reg}, 3',
        f'  %fov.ly_s = lshr i32 {flat_reg}, 2',
        '  %fov.ly = and i32 %fov.ly_s, 3',
        f'  %fov.lz = lshr i32 {flat_reg}, 4',
        # Tier 1 (2x1x1, flat 0..31): ex=((lx&1)<<1)|px, ey=ly, ez=(lz<<1)|((lx>>1)&1)
        '  %fov.lx0 = and i32 %fov.lx, 1',
        '  %fov.ex_even = shl nuw nsw i32 %fov.lx0, 1',
        '  %fov.ex_c = or i32 %fov.ex_even, %fov.px',
        '  %fov.lx1 = lshr i32 %fov.lx, 1',
        '  %fov.lz2 = shl nuw nsw i32 %fov.lz, 1',
        '  %fov.ez1 = or i32 %fov.lz2, %fov.lx1',
        # Tier 2 (2x2x1, flat 0..15): ex=((lx&1)<<1)|px, ey=(((lx>>1)&1)<<1)|py, ez=ly
        '  %fov.ey2_even = shl nuw nsw i32 %fov.lx1, 1',
        '  %fov.ey2 = or i32 %fov.ey2_even, %fov.py',
        '  %fov.tx_c = add i32 %fov.gx4, %fov.ex_c',
        '  %fov.ty1 = add i32 %fov.gy4, %fov.ly',
        '  %fov.ty2 = add i32 %fov.gy4, %fov.ey2',
        '  %fov.tz1 = add i32 %fov.gz4, %fov.ez1',
        '  %fov.tz2 = add i32 %fov.gz4, %fov.ly',
        f'  %fov.tx_eff = select i1 %fov.t0, i32 {tx_reg}, i32 %fov.tx_c',
        f'  %fov.ty_12 = select i1 %fov.t2, i32 %fov.ty2, i32 %fov.ty1',
        f'  %fov.ty_eff = select i1 %fov.t0, i32 {ty_reg}, i32 %fov.ty_12',
        f'  %fov.tz_12 = select i1 %fov.t2, i32 %fov.tz2, i32 %fov.tz1',
        f'  %fov.tz_eff = select i1 %fov.t0, i32 {tz_reg}, i32 %fov.tz_12',
    ]) + '\n'

    # Replace all downstream uses of tx_reg / ty_reg / tz_reg after the prelude.
    ins_pos = m_ids.end()
    head = ir[:ins_pos] + prelude
    tail = ir[ins_pos:]
    tail, nx = re.subn(rf'{re.escape(tx_reg)}(?!\d)', '%fov.tx_eff', tail)
    tail, ny = re.subn(rf'{re.escape(ty_reg)}(?!\d)', '%fov.ty_eff', tail)
    tail, nz = re.subn(rf'{re.escape(tz_reg)}(?!\d)', '%fov.tz_eff', tail)
    if nx != 5 or ny != 5 or nz != 5:
        raise ValueError(f'Expected 5 downstream uses of tx/ty/tz, got ({nx}, {ny}, {nz})')
    ir = head + tail

    # 4. Split barrier #1: retire Warp 1 (flat >= 32) straight to barrier #2 when tier >= 1.
    b1_anchor = barriers[0].group(0)
    b1_repl = (
        b1_anchor
        + f'  %fov.is_w1 = icmp uge i32 {flat_reg}, 32\n'
        + '  %fov.skip_w1 = and i1 %fov.t_nz, %fov.is_w1\n'
        + f'  br i1 %fov.skip_w1, label %{b2_lbl}, label %fov.b1_cont\n\n'
        + 'fov.b1_cont:\n'
    )
    ir = replace_exact(ir, b1_anchor, b1_repl)
    ir = ir.replace(f', %{b1_lbl} ]', ', %fov.b1_cont ]')

    # 5. Split immediately after WaveActiveBallot: retire Warp 0 lanes 16..31 (flat >= 16) in tier 2.
    m_ballot = re.search(
        r'(?m)^; <label>:(\d+)[^\n]*\n(?:  [^\n]+\n){1,4}'
        r'  (%\d+) = call %dx\.types\.fouri32 @dx\.op\.waveActiveBallot\(i32 116, i1 %\d+\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.fouri32 \2, 0\n',
        ir,
    )
    if not m_ballot:
        raise ValueError('Could not locate WaveActiveBallot block')
    bal_lbl = m_ballot.group(1)
    bal_anchor = m_ballot.group(0)
    bal_repl = (
        bal_anchor
        + f'  %fov.is_h1 = icmp uge i32 {flat_reg}, 16\n'
        + '  %fov.skip_h1 = and i1 %fov.t2, %fov.is_h1\n'
        + f'  br i1 %fov.skip_h1, label %{b2_lbl}, label %fov.b2_cont\n\n'
        + 'fov.b2_cont:\n'
    )
    ir = replace_exact(ir, bal_anchor, bal_repl)
    ir = ir.replace(f', %{bal_lbl} ]', ', %fov.b2_cont ]')

    # 6. Duplicate both textureStore.f32 exits across 2x1 (tier >= 1) and 2x2 (tier == 2).
    store_pat = re.compile(
        rf'(?m)^  call void @dx\.op\.textureStore\.f32\(i32 67, %dx\.types\.Handle (%\d+), i32 %fov\.tx_eff, i32 %fov\.ty_eff, i32 %fov\.tz_eff, (float [^\n]+)\)\n'
        rf'  br label %{b2_lbl}\n'
    )
    stores = list(store_pat.finditer(ir))
    if len(stores) != 2:
        raise ValueError(f'Expected 2 textureStore.f32 -> br %{b2_lbl} blocks, found {len(stores)}')
    for idx in range(len(stores) - 1, -1, -1):
        m = stores[idx]
        u_h, vals = m.group(1), m.group(2)
        p = f'fov.st{idx}'
        orig_store_line = m.group(0).splitlines()[0]
        repl = '\n'.join([
            orig_store_line,
            f'  br i1 %fov.t0, label %{b2_lbl}, label %{p}.r1',
            '',
            f'{p}.r1:',
            f'  %{p}.x1 = xor i32 %fov.tx_eff, 1',
            f'  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle {u_h}, i32 %{p}.x1, i32 %fov.ty_eff, i32 %fov.tz_eff, {vals})',
            f'  br i1 %fov.t2, label %{p}.r2, label %{b2_lbl}',
            '',
            f'{p}.r2:',
            f'  %{p}.y1 = xor i32 %fov.ty_eff, 1',
            f'  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle {u_h}, i32 %fov.tx_eff, i32 %{p}.y1, i32 %fov.tz_eff, {vals})',
            f'  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle {u_h}, i32 %{p}.x1, i32 %{p}.y1, i32 %fov.tz_eff, {vals})',
            f'  br label %{b2_lbl}',
        ]) + '\n'
        ir = ir[:m.start()] + repl + ir[m.end():]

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
    verify_4x4x4_remaps()
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--in', dest='src', type=Path, required=True, help='Input asym_fog .dxil')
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
