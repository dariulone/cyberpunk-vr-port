"""Eye-tracked foveated ScreenSpaceReflections DXIL patcher (Work Item 3, Prototype 2).

Reads live eye-tracked gaze parameters from cb6[44] (bytes 704..719, inside the 3x256B = 768B CBV page
of CB_SSRRaymarch's 656B engine block, immediately after ssr_merge's rows 41..43):
  cb6[44].x : pack_unorm16(left_gaze_u,  left_gaze_v)   (or active eye when engine_stereo == 0)
  cb6[44].y : pack_unorm16(right_gaze_u, right_gaze_v)
  cb6[44].z : pack_unorm16(r_in, r_out)                 (eye-UV radial ring thresholds)
  cb6[44].w : 0x46535200 | mode                         ("FSR\\0" tag + mode 0..3)

Modes (evaluated once per 8x8 threadgroup center so every warp executes uniform ray & step counts):
  0 = Off          (bit-exact original rays & step count)
  1 = Conservative (fovea 100%, mid ~50% rays / ~60% steps, outer ~33% rays / ~35% steps)
  2 = Balanced     (fovea 100%, mid 1 ray / 50% steps,      outer 1 ray / 35% steps)
  3 = Aggressive   (fovea 100%, mid 1 ray / 35% steps,      outer 1 ray / 25% steps)

Supports both:
  - Raw Cyberpunk 2.5 SSR trace DXIL (e.g. 9c9679515ec51bd3): applies asym_ssr's 2.5 recipe
    (shift_reconstruction + wide_merge + stereo_cross) first, then layers foveation.
  - Already-patched src/Shaders/asym_ssr/*.dxil indirect trace twins (07c867b70fba5da4,
    c827b32cf54f25fb, 8661cc86756e2ecc, b86f8871454997e6, acaedc11005a92d0): layers foveation directly.
"""
import argparse
import re
import struct
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'hidden_area_tests'))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import ham_shaders as ham
import dxil_container as dc
import asym_ssr_shaders as asym_ssr

FOV_ROW = 44
FOV_BLOCK_BYTES = 720
FOV_TAG_HI24 = 0x46535200  # "FSR\0"

# (orig_rays) -> {mode: (mid_rays, outer_rays)}
RAY_PROFILES = {
    16: {1: (8, 4), 2: (4, 2), 3: (4, 1)},
    4:  {1: (2, 1), 2: (1, 1), 3: (1, 1)},
    3:  {1: (2, 1), 2: (1, 1), 3: (1, 1)},
    2:  {1: (2, 1), 2: (1, 1), 3: (1, 1)},
    1:  {1: (1, 1), 2: (1, 1), 3: (1, 1)},
}

# (orig_steps) -> {mode: (mid_steps, outer_steps)} — all multiples of 4 (inner loop steps by 4)
STEP_PROFILES = {
    128: {1: (64, 32), 2: (48, 24), 3: (32, 16)},
    64:  {1: (32, 20), 2: (24, 16), 3: (16, 12)},
    32:  {1: (20, 12), 2: (16, 12), 3: (12, 8)},
    24:  {1: (16, 12), 2: (12, 8),  3: (8, 8)},
}


def llvm_f32(val: float) -> str:
    """Format an IEEE-754 float32 as an LLVM IR double-hex literal (or exact decimal)."""
    d = struct.unpack('<f', struct.pack('<f', val))[0]
    if d == 0.0:
        return '0.000000e+00'
    if d == 1.0:
        return '1.000000e+00'
    if d == 0.5:
        return '5.000000e-01'
    if d == 0.25:
        return '2.500000e-01'
    if d == 0.0625:
        return '6.250000e-02'
    bits = struct.unpack('<Q', struct.pack('<d', d))[0]
    return f'0x{bits:016X}'


def grow_cb6_metadata(ir: str, target_bytes: int = FOV_BLOCK_BYTES) -> str:
    pattern = re.compile(
        r'(?m)^(!\d+ = !\{i32 \d+, [^,]+\* undef, !"", i32 0, i32 6, i32 1, i32 )(\d+)(, null\})$'
    )
    matches = list(pattern.finditer(ir))
    if len(matches) != 1:
        raise ValueError(f'expected 1 cb6 metadata entry, found {len(matches)}')
    m = matches[0]
    cur = int(m.group(2))
    if cur < 656 or cur > 768:
        raise ValueError(f'unexpected cb6 size {cur} (expected 656..768)')
    new_size = max(cur, target_bytes)
    return ir[:m.start()] + m.group(1) + str(new_size) + m.group(3) + ir[m.end():]


def ensure_dot2_decl(ir: str) -> str:
    if '@dx.op.dot2.f32(' in ir:
        return ir
    decl = '; Function Attrs: nounwind readnone\ndeclare float @dx.op.dot2.f32(i32, float, float, float, float) #0\n'
    m = re.search(r'(?m)^declare ', ir)
    if not m:
        raise ValueError('could not find declare section for dot2.f32')
    return ir[:m.start()] + decl + ir[m.start():]


def patch_ir(ir: str) -> tuple[str, dict]:
    if '%fov.ssr.' in ir:
        raise ValueError('IR already has foveated SSR patch')

    # 1. Handles: cb0 (stereo flag) and cb6 (SSR params + cb6[44])
    m_b0 = re.search(
        r'(?m)^  (%\d+) = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 2, i32 \d+, i32 0, i1 false\)',
        ir,
    )
    m_b6 = re.search(
        r'(?m)^  (%\d+) = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 2, i32 \d+, i32 6, i1 false\)',
        ir,
    )
    if not m_b0 or not m_b6:
        raise ValueError('missing cb0 or cb6 handle')
    b0, b6 = m_b0.group(1), m_b6.group(1)

    # 2. Entry-block stereo flag (%stereo_on), right-eye flag (%is_right), and pixel coords (%px_x, %px_y)
    #    %29 = or i32 %26, %28   (single-eye pixel X)
    #    %30 = add i32 %27, %20  (pixel Y)
    m_px = re.search(
        r'(?m)^  (%\d+) = and i32 %\d+, 31\n'
        r'  (%\d+) = or i32 %\d+, \1\n'
        r'  (%\d+) = add (?:nuw )?(?:nsw )?i32 %\d+, %\d+$',
        ir,
    )
    if not m_px:
        raise ValueError('could not find indirect tile pixel coordinates (px_x, px_y)')
    px_x, px_y = m_px.group(2), m_px.group(3)

    m_stereo = re.search(
        r'(?m)^  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle '
        + re.escape(b0) + r', i32 32\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \1, 0\n'
        r'  (%\d+) = icmp ne i32 \2, 0\n'
        r'  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle '
        + re.escape(b6) + r', i32 40\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \4, 3\n'
        r'  (%\d+) = icmp eq i32 \5, 2$',
        ir,
    )
    if not m_stereo:
        raise ValueError('could not find engine_stereo / right-eye flags')
    stereo_on, is_right = m_stereo.group(3), m_stereo.group(6)

    # 3. Pixel-to-NDC scale cb6[32].zw (loaded in block dominating the work block)
    m_scale = re.search(
        r'(?m)^  (%\d+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle '
        + re.escape(b6) + r', i32 32\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 \1, 2\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 \1, 3$',
        ir,
    )
    if not m_scale:
        raise ValueError('could not find cb6[32].zw pixel scale load')
    inv_w_raw, inv_h_raw = m_scale.group(2), m_scale.group(3)

    # 4. Work block (right after roughness/depth early-out branch, before blue noise & ray loop)
    m_work = re.search(
        r'(?m)^  br i1 %\d+, label %(\d+), label %(\d+)\n\n; <label>:\1[^\n]*\n'
        r'(?:  call void @dx\.op\.textureStore[^\n]*\n)+'
        r'  br label %\d+\n\n; <label>:\2[^\n]*\n',
        ir,
    )
    if not m_work:
        raise ValueError('could not find roughness/depth early-out -> work block')
    work_insert_pos = m_work.end()

    # 5. Detect outer ray loop (optional — present on 2-, 3-, and 16-ray shaders, absent on 1-ray shaders)
    m_ray = re.search(
        r'(?m)^  (%\d+) = add (?:nuw )?(?:nsw )?i32 (%\d+), 1\n'
        r'  (%\d+) = icmp eq i32 \1, (\d+)\n'
        r'  br i1 \3, label %(\d+), label %(\d+)$',
        ir,
    )
    if m_ray:
        ray_inc, ray_idx, ray_cmp, orig_rays_str, ray_exit_lbl, ray_hdr_lbl = m_ray.groups()
        orig_rays = int(orig_rays_str)
    else:
        ray_inc = ray_idx = ray_cmp = ray_exit_lbl = ray_hdr_lbl = None
        orig_rays = 1
    if orig_rays not in RAY_PROFILES:
        raise ValueError(f'unsupported orig_rays={orig_rays}')

    # 6. Detect inner march step loop (dynamic %var or constant integer 24/64/128)
    m_step = re.search(
        r'(?m)^  (%\d+) = add (?:nuw )?(?:nsw )?i32 (%\d+), 4\n'
        r'  (%\d+) = icmp ult i32 \1, (%\d+|\d+)$',
        ir,
    )
    if not m_step:
        raise ValueError('could not find inner ray-march step loop (add ..., 4 / icmp ult)')
    step_inc, step_phi, step_cmp, step_bound = m_step.groups()
    dynamic_steps = step_bound.startswith('%')

    if dynamic_steps:
        m_dyn = re.search(
            r'(?m)^  ' + re.escape(step_bound) + r' = select i1 (%\d+), i32 (%\d+), i32 (\d+)$',
            ir,
        )
        if not m_dyn:
            raise ValueError(f'could not find dynamic step count select for {step_bound}')
        orig_steps = int(m_dyn.group(3))
    else:
        orig_steps = int(step_bound)

    if orig_steps not in STEP_PROFILES:
        raise ValueError(f'unsupported orig_steps={orig_steps}')

    # Verify constant-step rsqrt site if not dynamic_steps
    rsqrt_var = None
    if not dynamic_steps:
        # Look for:
        #   %R = call float @dx.op.unary.f32(i32 25, float %...) ; Rsqrt
        #   %dx = fmul fast float %R, %...
        #   %dy = fmul fast float %R, %...
        #   %dz = fmul fast float %..., %R
        #   %sdx = fmul fast float %dx, <1/(orig_steps+1)>
        m_rsq = re.search(
            r'(?m)^  (%\d+) = call float @dx\.op\.unary\.f32\(i32 25, float %\d+\)[^\n]*\n'
            r'  (%\d+) = fmul fast float \1, %\d+\n'
            r'  (%\d+) = fmul fast float \1, %\d+\n'
            r'  (%\d+) = fmul fast float %\d+, \1\n'
            r'  (%\d+) = fmul fast float \2, (0x[0-9A-Fa-f]+|[0-9.e+\-]+)\n'
            r'  (%\d+) = fmul fast float \3, \6\n'
            r'  (%\d+) = fmul fast float \4, \6$',
            ir,
        )
        if not m_rsq:
            raise ValueError('could not find constant-step rsqrt / 1/(N+1) scale site')
        rsqrt_var = m_rsq.group(1)
        rsq_uses = re.findall(r'(?<!\w)' + re.escape(rsqrt_var) + r'(?!\w)', ir)
        # 1 def + 3 uses (%dx, %dy, %dz)
        if len(rsq_uses) != 4:
            raise ValueError(f'expected 4 occurrences of {rsqrt_var}, found {len(rsq_uses)}')

    # 7. Build foveation prelude inserted at start of work block (after early-out!)
    rp = RAY_PROFILES[orig_rays]
    sp = STEP_PROFILES[orig_steps]
    orig_inv_lit = llvm_f32(1.0 / orig_rays)
    inv_65535 = llvm_f32(1.0 / 65535.0)
    orig_steps_p1 = llvm_f32(float(orig_steps + 1))
    # Dynamic-step shaders compute umin(origst, %fov.ssr.steps): use -1 (u32::MAX) when off or in the fovea
    # so an engine-supplied cb6[40].y > orig_steps is preserved bit-exactly rather than silently clamped.
    unclamped_steps = -1 if dynamic_steps else orig_steps

    prelude_lines = [
        f'  %fov.ssr.row = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {b6}, i32 {FOV_ROW})',
        '  %fov.ssr.w0 = extractvalue %dx.types.CBufRet.i32 %fov.ssr.row, 0',
        '  %fov.ssr.w1 = extractvalue %dx.types.CBufRet.i32 %fov.ssr.row, 1',
        '  %fov.ssr.w2 = extractvalue %dx.types.CBufRet.i32 %fov.ssr.row, 2',
        '  %fov.ssr.w3 = extractvalue %dx.types.CBufRet.i32 %fov.ssr.row, 3',
        '  %fov.ssr.hi = and i32 %fov.ssr.w3, -256',
        f'  %fov.ssr.tagok = icmp eq i32 %fov.ssr.hi, {FOV_TAG_HI24}',
        '  %fov.ssr.rawm = and i32 %fov.ssr.w3, 255',
        '  %fov.ssr.mode = select i1 %fov.ssr.tagok, i32 %fov.ssr.rawm, i32 0',
        '  %fov.ssr.on = icmp ne i32 %fov.ssr.mode, 0',
        # 8x8 threadgroup center UV (uniform across all 64 lanes of the threadgroup -> zero warp divergence)
        f'  %fov.ssr.bx = and i32 {px_x}, -8',
        '  %fov.ssr.cx = or i32 %fov.ssr.bx, 4',
        f'  %fov.ssr.by = and i32 {px_y}, -8',
        '  %fov.ssr.cy = or i32 %fov.ssr.by, 4',
        '  %fov.ssr.fx = uitofp i32 %fov.ssr.cx to float',
        '  %fov.ssr.fy = uitofp i32 %fov.ssr.cy to float',
        f'  %fov.ssr.hinvw = fmul fast float {inv_w_raw}, 5.000000e-01',
        f'  %fov.ssr.invw = select i1 {stereo_on}, float {inv_w_raw}, float %fov.ssr.hinvw',
        f'  %fov.ssr.invh = fmul fast float {inv_h_raw}, 5.000000e-01',
        '  %fov.ssr.u = fmul fast float %fov.ssr.fx, %fov.ssr.invw',
        '  %fov.ssr.v = fmul fast float %fov.ssr.fy, %fov.ssr.invh',
        # Gaze eye selection: left=w0, right=w1 under EngineStereo; w0 under legacy 2-view stereo
        f'  %fov.ssr.user = and i1 {stereo_on}, {is_right}',
        '  %fov.ssr.gw = select i1 %fov.ssr.user, i32 %fov.ssr.w1, i32 %fov.ssr.w0',
        '  %fov.ssr.gui = and i32 %fov.ssr.gw, 65535',
        '  %fov.ssr.gvi = lshr i32 %fov.ssr.gw, 16',
        '  %fov.ssr.guf = uitofp i32 %fov.ssr.gui to float',
        '  %fov.ssr.gvf = uitofp i32 %fov.ssr.gvi to float',
        f'  %fov.ssr.gu = fmul fast float %fov.ssr.guf, {inv_65535}',
        f'  %fov.ssr.gv = fmul fast float %fov.ssr.gvf, {inv_65535}',
        # Radii r_in / r_out
        '  %fov.ssr.rini = and i32 %fov.ssr.w2, 65535',
        '  %fov.ssr.routi = lshr i32 %fov.ssr.w2, 16',
        '  %fov.ssr.rinf = uitofp i32 %fov.ssr.rini to float',
        '  %fov.ssr.routf = uitofp i32 %fov.ssr.routi to float',
        f'  %fov.ssr.rin = fmul fast float %fov.ssr.rinf, {inv_65535}',
        f'  %fov.ssr.rout = fmul fast float %fov.ssr.routf, {inv_65535}',
        # Radial distance squared vs r_in^2 and r_out^2
        '  %fov.ssr.du = fsub fast float %fov.ssr.u, %fov.ssr.gu',
        '  %fov.ssr.dv = fsub fast float %fov.ssr.v, %fov.ssr.gv',
        '  %fov.ssr.d2 = call float @dx.op.dot2.f32(i32 54, float %fov.ssr.du, float %fov.ssr.dv, float %fov.ssr.du, float %fov.ssr.dv)',
        '  %fov.ssr.rin2 = fmul fast float %fov.ssr.rin, %fov.ssr.rin',
        '  %fov.ssr.rout2 = fmul fast float %fov.ssr.rout, %fov.ssr.rout',
        '  %fov.ssr.out_in = fcmp fast oge float %fov.ssr.d2, %fov.ssr.rin2',
        '  %fov.ssr.out_out = fcmp fast oge float %fov.ssr.d2, %fov.ssr.rout2',
        '  %fov.ssr.m1 = icmp eq i32 %fov.ssr.mode, 1',
        '  %fov.ssr.m2 = icmp eq i32 %fov.ssr.mode, 2',
        # Step cap selection
        f'  %fov.ssr.sm23 = select i1 %fov.ssr.m2, i32 {sp[2][0]}, i32 {sp[3][0]}',
        f'  %fov.ssr.sm = select i1 %fov.ssr.m1, i32 {sp[1][0]}, i32 %fov.ssr.sm23',
        f'  %fov.ssr.so23 = select i1 %fov.ssr.m2, i32 {sp[2][1]}, i32 {sp[3][1]}',
        f'  %fov.ssr.so = select i1 %fov.ssr.m1, i32 {sp[1][1]}, i32 %fov.ssr.so23',
        f'  %fov.ssr.s_in = select i1 %fov.ssr.out_in, i32 %fov.ssr.sm, i32 {unclamped_steps}',
        '  %fov.ssr.s_ring = select i1 %fov.ssr.out_out, i32 %fov.ssr.so, i32 %fov.ssr.s_in',
        f'  %fov.ssr.steps = select i1 %fov.ssr.on, i32 %fov.ssr.s_ring, i32 {unclamped_steps}',
    ]

    if not dynamic_steps:
        prelude_lines += [
            '  %fov.ssr.stf = uitofp i32 %fov.ssr.steps to float',
            '  %fov.ssr.stp1 = fadd fast float %fov.ssr.stf, 1.000000e+00',
            f'  %fov.ssr.sdyn = fdiv fast float {orig_steps_p1}, %fov.ssr.stp1',
            '  %fov.ssr.sscale = select i1 %fov.ssr.on, float %fov.ssr.sdyn, float 1.000000e+00',
        ]

    if orig_rays > 1:
        prelude_lines += [
            f'  %fov.ssr.rm23 = select i1 %fov.ssr.m2, i32 {rp[2][0]}, i32 {rp[3][0]}',
            f'  %fov.ssr.rm = select i1 %fov.ssr.m1, i32 {rp[1][0]}, i32 %fov.ssr.rm23',
            f'  %fov.ssr.ro23 = select i1 %fov.ssr.m2, i32 {rp[2][1]}, i32 {rp[3][1]}',
            f'  %fov.ssr.ro = select i1 %fov.ssr.m1, i32 {rp[1][1]}, i32 %fov.ssr.ro23',
            f'  %fov.ssr.r_in = select i1 %fov.ssr.out_in, i32 %fov.ssr.rm, i32 {orig_rays}',
            '  %fov.ssr.r_ring = select i1 %fov.ssr.out_out, i32 %fov.ssr.ro, i32 %fov.ssr.r_in',
            f'  %fov.ssr.rays = select i1 %fov.ssr.on, i32 %fov.ssr.r_ring, i32 {orig_rays}',
            '  %fov.ssr.raysf = uitofp i32 %fov.ssr.rays to float',
            '  %fov.ssr.invrdyn = fdiv fast float 1.000000e+00, %fov.ssr.raysf',
            f'  %fov.ssr.invr = select i1 %fov.ssr.on, float %fov.ssr.invrdyn, float {orig_inv_lit}',
        ]

    prelude = '\n'.join(prelude_lines) + '\n'
    ir = ir[:work_insert_pos] + prelude + ir[work_insert_pos:]

    # 8. Patch step count
    if dynamic_steps:
        # Replace `%510 = select i1 %509, i32 %508, i32 32` with umin(orig, %fov.ssr.steps)
        old_dyn = m_dyn.group(0)
        new_dyn = (
            f'  %fov.ssr.origst = select i1 {m_dyn.group(1)}, i32 {m_dyn.group(2)}, i32 {orig_steps}\n'
            f'  %fov.ssr.stlt = icmp ult i32 %fov.ssr.origst, %fov.ssr.steps\n'
            f'  {step_bound} = select i1 %fov.ssr.stlt, i32 %fov.ssr.origst, i32 %fov.ssr.steps'
        )
        ir, n = re.subn(r'(?m)^' + re.escape(old_dyn) + r'$', lambda _: new_dyn, ir, count=1)
        if n != 1:
            raise ValueError('failed to rewrite dynamic step count select')
    else:
        # Scale rsqrt_var by %fov.ssr.sscale and replace constant step bound in icmp ult
        old_rsq_line = re.search(
            r'(?m)^  ' + re.escape(rsqrt_var) + r' = call float @dx\.op\.unary\.f32\(i32 25, float (%\d+)\).*$',
            ir,
        )
        if not old_rsq_line:
            raise ValueError(f'could not find rsqrt line for {rsqrt_var}')
        new_rsq = (
            f'  %fov.ssr.rsqraw = call float @dx.op.unary.f32(i32 25, float {old_rsq_line.group(1)})\n'
            f'  {rsqrt_var} = fmul fast float %fov.ssr.rsqraw, %fov.ssr.sscale'
        )
        ir, n = re.subn(r'(?m)^' + re.escape(old_rsq_line.group(0)) + r'$', lambda _: new_rsq, ir, count=1)
        if n != 1:
            raise ValueError('failed to rewrite constant-step rsqrt')
        old_cmp = f'  {step_cmp} = icmp ult i32 {step_inc}, {orig_steps}'
        new_cmp = f'  {step_cmp} = icmp ult i32 {step_inc}, %fov.ssr.steps'
        ir, n = re.subn(r'(?m)^' + re.escape(old_cmp) + r'$', lambda _: new_cmp, ir, count=1)
        if n != 1:
            raise ValueError('failed to rewrite constant-step loop bound')
        # Also cap two-phase stereo_cross Phase 2 latch when present
        old_p2 = f'  %asym.ssx.p2.has = icmp ult i32 %asym.ssx.p2.inc, {orig_steps}'
        new_p2 = '  %asym.ssx.p2.has = icmp ult i32 %asym.ssx.p2.inc, %fov.ssr.steps'
        ir = ir.replace(old_p2, new_p2)

    # 9. Patch outer ray loop bound + Hammersley 1/N + final 4-channel average 1/N
    if orig_rays > 1:
        # 9a. Loop exit compare: icmp eq -> icmp uge against %fov.ssr.rays
        old_ray_cmp = f'  {ray_cmp} = icmp eq i32 {ray_inc}, {orig_rays}'
        new_ray_cmp = f'  {ray_cmp} = icmp uge i32 {ray_inc}, %fov.ssr.rays'
        ir, n = re.subn(r'(?m)^' + re.escape(old_ray_cmp) + r'$', lambda _: new_ray_cmp, ir, count=1)
        if n != 1:
            raise ValueError('failed to rewrite outer ray loop compare')

        # 9b. Hammersley stratification: %f = uitofp i32 %ray_idx to float; %s = fmul fast float %f, <1/N>
        m_ham = re.search(
            r'(?m)^(  (%\d+) = uitofp i32 ' + re.escape(ray_idx) + r' to float\n'
            r'  (%\d+) = fmul fast float \2, )' + re.escape(orig_inv_lit) + r'$',
            ir,
        )
        if not m_ham:
            raise ValueError(f'could not find Hammersley stratification fmul for {ray_idx} * {orig_inv_lit}')
        ir = ir[:m_ham.start()] + m_ham.group(1) + '%fov.ssr.invr' + ir[m_ham.end():]

        # 9c. Final 4-channel average right at the start of ray_exit_lbl
        m_exit = re.search(
            r'(?m)^(; <label>:' + re.escape(ray_exit_lbl) + r'[^\n]*\n)'
            r'(  %\d+ = fmul fast float %\d+, )' + re.escape(orig_inv_lit) + r'\n'
            r'(  %\d+ = fmul fast float %\d+, )' + re.escape(orig_inv_lit) + r'\n'
            r'(  %\d+ = fmul fast float %\d+, )' + re.escape(orig_inv_lit) + r'\n'
            r'(  %\d+ = fmul fast float %\d+, )' + re.escape(orig_inv_lit) + r'$',
            ir,
        )
        if not m_exit:
            raise ValueError(f'could not find 4-channel ray average at label %{ray_exit_lbl}')
        repl_exit = (
            m_exit.group(1)
            + m_exit.group(2) + '%fov.ssr.invr\n'
            + m_exit.group(3) + '%fov.ssr.invr\n'
            + m_exit.group(4) + '%fov.ssr.invr\n'
            + m_exit.group(5) + '%fov.ssr.invr'
        )
        ir = ir[:m_exit.start()] + repl_exit + ir[m_exit.end():]

    ir = ensure_dot2_decl(ir)
    ir = grow_cb6_metadata(ir, FOV_BLOCK_BYTES)
    info = dict(
        orig_rays=orig_rays,
        orig_steps=orig_steps,
        dynamic_steps=dynamic_steps,
        px=(px_x, px_y),
        stereo=(stereo_on, is_right),
    )
    return ir, info


def apply_asym_ssr_25(ir: str, *, include_merge: bool = False) -> str:
    """Apply Cyberpunk 2.5 asym_ssr shift_reconstruction + stereo_cross (and optionally wide_merge)."""
    asym_ssr.TANGENT_ROW = 33
    asym_ssr.PIXEL_SCALE_ROW = 32
    asym_ssr.PIXEL_OFFSET = (36, 0)
    asym_ssr.CAMERA_ROW = 41
    asym_ssr.STORE_ROW = 42
    asym_ssr.MODE_ROW = 43
    asym_ssr.BLOCK_BYTES = 704
    ir, _ = asym_ssr.shift_reconstruction(ir)
    if include_merge:
        ir, _ = asym_ssr.wide_merge(ir)
    ir, _ = asym_ssr.stereo_cross(ir)
    return ir


def patch_dxil(dxil_bytes: bytes, *, apply_asym: bool = False, include_merge: bool = False) -> tuple[bytes, dict]:
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        ir = ham.disassemble(dxil_bytes, work)
        if apply_asym:
            ir = apply_asym_ssr_25(ir, include_merge=include_merge)
        ir, info = patch_ir(ir)
        out = ham.assemble(ir, work)
    if dc.dxil_hash(out) != out[4:20]:
        raise RuntimeError('DXIL validator hash mismatch')
    return out, info


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('--in', dest='src', type=Path, required=True, help='input .dxil file')
    ap.add_argument('--out', type=Path, required=True, help='output patched .dxil file')
    ap.add_argument('--apply-asym', action='store_true',
                    help='apply 2.5 asym_ssr shift_reconstruction before foveation (for raw game shaders like 9c9679515ec51bd3)')
    ap.add_argument('--include-merge', action='store_true',
                    help='with --apply-asym, also apply wide_merge + stereo_cross (adds ~0.28 ms inner-loop overhead)')
    ap.add_argument('--dump-ll', type=Path, default=None, help='optional path to dump patched LLVM IR')
    args = ap.parse_args()

    src_bytes = args.src.read_bytes()
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        ir = ham.disassemble(src_bytes, work)
        if args.apply_asym:
            ir = apply_asym_ssr_25(ir, include_merge=args.include_merge)
        ir, info = patch_ir(ir)
        if args.dump_ll is not None:
            args.dump_ll.parent.mkdir(parents=True, exist_ok=True)
            args.dump_ll.write_text(ir, encoding='utf-8')
        out_bytes = ham.assemble(ir, work)
    if dc.dxil_hash(out_bytes) != out_bytes[4:20]:
        raise RuntimeError('DXIL validator hash mismatch')
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_bytes(out_bytes)
    print(f'OK {args.src.name} -> {args.out} ({len(src_bytes)} -> {len(out_bytes)} B) {info}')
    return 0


if __name__ == '__main__':
    sys.exit(main())
