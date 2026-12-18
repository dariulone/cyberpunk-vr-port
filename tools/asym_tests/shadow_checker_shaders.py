"""Foveated RT local shadows: trace 1 pixel in 4 outside a radius around the gaze, rebuild the rest in the filter.

Two twins in the stereo_rt folder (Cyberpunk 2077 2.51):
  - 9487cc6fab9a6e76 : rgs_shadow_main for local lights (RenderRayTracedLocalShadow, one DispatchRays per eye,
                       2197x2175 at the default resolution). Outside the radius, 3 of every 4 pixels (all but
                       even-x even-y) skip the screen-space march and the TraceRay and store a marker (2e4) in the
                       light's localShadowImage slot instead of a hit distance (0 = light doesn't reach, >0 = blocker
                       distance, 1e4 = miss). Lights without a filter slot (slot 255, shadowed in the lighting pass
                       straight from the bitmask) are never skipped. The marker's bitmask bit says "lit".
  - 3ed0bd4a1957e0cc : FilterRayTracedLocalShadow pass 1, on top of patch_local_shadow_pass1 (the port's foveated
                       pass 1). A marker centre starts with zero weight and always runs the 3x3; marker neighbours get
                       no weight (as 0 already did). So a skipped pixel becomes the depth-weighted average of its traced
                       neighbours. If every neighbour is rejected it falls back to "lit" (1.0).

Unlike skipping the sun-shadow RayGens (500440b491ec2e35 / b1437e17a2ee831f, which return unoccluded light and cut
sunlit rings), no skipped pixel is left without a value: the filter that already runs on every pixel rebuilds it.

Switch: cb6[206].w (bytes 3308..3311, unused tail padding after the 3300-byte RaytracingCommonConstants, keeping
cb6[207].w dedicated to PT/RTXDI far-periphery & RTXDI spatial flags), written by the DLL from vrport.ini
`xr_shadow_checker` (CyberpunkVR_ShadowCheckerRadius), only honoured with the "FRT" tag in cb6[207].z:
  bits 0..15 : radius in thousandths of the eye's half-diagonal (0 = off: both twins behave as without this patch)
  bit 17     : 1 in 4 (even-x even-y traced). Without it: a 1-in-2 checkerboard.
  bit 18     : centre on the port's gaze (cb6[207].x, unorm16 u | v << 16, eye-local) instead of the eye's middle.
  bit 20     : debug, skipped pixels store 0 ("light doesn't reach") so the skip pattern shows dark.
Recommended: 393516 (= 300 | bit 17 | bit 18): gaze-centred, radius 0.3, 1 in 4.

Run through foveated_rt_trace_shaders.py (which composes these patches into its pass-1 twin and adds the RayGen), or
standalone: python shadow_checker_shaders.py --cache <staticshader_final.cache> [--out src/Shaders/stereo_rt]
"""
import argparse
import struct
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

RAYGEN = '9487cc6fab9a6e76'
PASS1 = '3ed0bd4a1957e0cc'


def _frt():
    import foveated_rt_trace_shaders as frt  # noqa: E402 (lazy: frt imports this module)
    return frt


def find_in_cache(data: bytes, want: str) -> bytes:
    """The DXBC container in the cache whose FNV-1a hash is `want`."""
    i = 0
    while True:
        i = data.find(b'DXBC', i)
        if i < 0:
            raise KeyError(want)
        size = struct.unpack_from('<I', data, i + 24)[0]
        if 32 <= size < 4_000_000 and f'{ham.fnv1a(data[i:i + size]):016x}' == want:
            return data[i:i + size]
        i += 4


def patch_raygen(ir: str) -> str:
    frt = _frt()
    tag = frt.s32(frt.TAG_HI24)
    ir = frt.grow_cb6_3300_to_3328(ir, 'gCommonConstants')
    anchor = '  %26 = fptosi float %24 to i32\n'
    block = '\n'.join([
        '  %cb.r207 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle %17, i32 207)',
        '  %cb.r206 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle %17, i32 206)',
        '  %cb.ctl = extractvalue %dx.types.CBufRet.i32 %cb.r207, 2',
        '  %cb.word = extractvalue %dx.types.CBufRet.i32 %cb.r206, 3',
        '  %cb.tag = and i32 %cb.ctl, -256',
        f'  %cb.tagok = icmp eq i32 %cb.tag, {tag}',
        '  %cb.radi = and i32 %cb.word, 65535',
        '  %cb.on0 = icmp ne i32 %cb.radi, 0',
        '  %cb.on = and i1 %cb.tagok, %cb.on0',
        '  %cb.radf = uitofp i32 %cb.radi to float',
        f'  %cb.rad = fmul fast float %cb.radf, {frt.flt(0.001)}',
        '  %cb.rad2 = fmul fast float %cb.rad, %cb.rad',
        # One DispatchRays per eye, like the port's own cb6[207] foveation: u = x / width, v = y / height.
        '  %cb.xf = uitofp i32 %20 to float',
        '  %cb.yf = uitofp i32 %21 to float',
        '  %cb.u0 = fdiv fast float %cb.xf, %23',
        '  %cb.v0 = fdiv fast float %cb.yf, %24',
        # centre: the gaze in [207].x when bit 18 asks for it and the port sent one, else the eye's middle
        '  %cb.gp = extractvalue %dx.types.CBufRet.i32 %cb.r207, 0',
        '  %cb.gaze0 = and i32 %cb.word, 262144',
        '  %cb.gazew = icmp ne i32 %cb.gaze0, 0',
        '  %cb.gpnz = icmp ne i32 %cb.gp, 0',
        '  %cb.usegaze = and i1 %cb.gazew, %cb.gpnz',
        '  %cb.gxi = and i32 %cb.gp, 65535',
        '  %cb.gyi = lshr i32 %cb.gp, 16',
        '  %cb.gxf = uitofp i32 %cb.gxi to float',
        '  %cb.gyf = uitofp i32 %cb.gyi to float',
        f'  %cb.gu = fmul fast float %cb.gxf, {frt.flt(1.0 / 65535.0)}',
        f'  %cb.gv = fmul fast float %cb.gyf, {frt.flt(1.0 / 65535.0)}',
        '  %cb.cu = select i1 %cb.usegaze, float %cb.gu, float 5.000000e-01',
        '  %cb.cv = select i1 %cb.usegaze, float %cb.gv, float 5.000000e-01',
        '  %cb.u = fsub fast float %cb.u0, %cb.cu',
        '  %cb.v = fsub fast float %cb.v0, %cb.cv',
        '  %cb.u2 = fmul fast float %cb.u, %cb.u',
        '  %cb.v2 = fmul fast float %cb.v, %cb.v',
        '  %cb.d2a = fadd fast float %cb.u2, %cb.v2',
        '  %cb.d2 = fmul fast float %cb.d2a, 2.000000e+00',
        '  %cb.outside = fcmp fast ogt float %cb.d2, %cb.rad2',
        # parity: 1-in-2 checkerboard, or with bit 17 only even-x even-y traced
        '  %cb.xy = xor i32 %20, %21',
        '  %cb.chk = and i32 %cb.xy, 1',
        '  %cb.quad0 = and i32 %cb.word, 131072',
        '  %cb.quad = icmp ne i32 %cb.quad0, 0',
        '  %cb.xo = or i32 %20, %21',
        '  %cb.q = and i32 %cb.xo, 1',
        '  %cb.par = select i1 %cb.quad, i32 %cb.q, i32 %cb.chk',
        '  %cb.odd = icmp ne i32 %cb.par, 0',
        '  %cb.s0 = and i1 %cb.on, %cb.outside',
        '  %cb.skip = and i1 %cb.s0, %cb.odd',
    ]) + '\n'
    ir = frt.replace_exact(ir, anchor, anchor + block)
    # Only lights with a filter slot are skipped: slot 255 is shadowed straight from the bitmask, with no rebuild.
    ir = frt.replace_exact(ir, '  %286 = and i32 %285, 255\n',
                           '  %286 = and i32 %285, 255\n'
                           '  %cb.hasslot = icmp ne i32 %286, 255\n'
                           '  %cb.skipl = and i1 %cb.skip, %cb.hasslot\n'
                           '  %cb.keepl = xor i1 %cb.skipl, true\n')
    # %183 gates the screen-space march; skipped pixels take neither the march nor the TraceRay
    ir = frt.replace_exact(ir, '  br i1 %183, label %666, label %865\n',
                           '  %cb.ss = and i1 %183, %cb.keepl\n  br i1 %cb.ss, label %666, label %865\n')
    ir = frt.replace_exact(
        ir,
        '  %868 = fcmp fast oeq float %866, 0.000000e+00\n  br i1 %868, label %869, label %928',
        '  %868 = fcmp fast oeq float %866, 0.000000e+00\n'
        '  %cb.sent = and i1 %868, %cb.skipl\n'
        '  %cb.tr = and i1 %868, %cb.keepl\n'
        '  br i1 %cb.tr, label %869, label %928')
    ir = frt.replace_exact(
        ir,
        '  %929 = phi float [ %927, %869 ], [ %866, %865 ]\n  %930 = fcmp fast olt float %929, 1.000000e+04\n',
        '  %929 = phi float [ %927, %869 ], [ %866, %865 ]\n'
        '  %cb.b20 = and i32 %cb.word, 1048576\n'
        '  %cb.dbg = icmp ne i32 %cb.b20, 0\n'
        '  %cb.mark = select i1 %cb.dbg, float 0.000000e+00, float 2.000000e+04\n'
        '  %cb.val = select i1 %cb.sent, float %cb.mark, float %929\n'
        '  %cb.hit = fcmp fast olt float %929, 1.000000e+04\n'
        '  %cb.nsent = xor i1 %cb.sent, true\n'
        '  %930 = and i1 %cb.hit, %cb.nsent\n')
    ir = frt.replace_exact(ir, 'float %929, float %929, float %929, float %929, i8 15)',
                           'float %cb.val, float %cb.val, float %cb.val, float %cb.val, i8 15)')
    return ir


def patch_pass1(ir: str) -> str:
    """On top of foveated_rt_trace_shaders.patch_local_shadow_pass1."""
    frt = _frt()
    # neighbours: a marker (> 1.5e4) gets no weight, like 0
    ir = frt.replace_exact(ir, '  %73 = fcmp fast une float %58, 0.000000e+00\n',
                           '  %cb.n1 = fcmp fast une float %58, 0.000000e+00\n'
                           '  %cb.n2 = fcmp fast olt float %58, 1.500000e+04\n'
                           '  %73 = and i1 %cb.n1, %cb.n2\n')
    # centre: a marker starts with zero weight and always runs the 3x3 (also in the port's skipped periphery blocks)
    ir = frt.replace_exact(
        ir,
        '  %44 = select i1 %42, float %29, float 0.000000e+00\n  br i1 %fov.run3x3, label %45, label %fov.skip3\n',
        '  %44 = select i1 %42, float %29, float 0.000000e+00\n'
        '  %cb.c = fcmp fast ogt float %29, 1.500000e+04\n'
        '  %cb.i43 = select i1 %cb.c, float 0.000000e+00, float %43\n'
        '  %cb.i44 = select i1 %cb.c, float 0.000000e+00, float %44\n'
        '  %cb.i48 = select i1 %cb.c, float 0.000000e+00, float 1.000000e+00\n'
        '  %cb.run = or i1 %fov.run3x3, %cb.c\n'
        '  br i1 %cb.run, label %45, label %fov.skip3\n')
    ir = frt.replace_exact(ir, '  %46 = phi float [ %43, %32 ], [ %93, %100 ]\n',
                           '  %46 = phi float [ %cb.i43, %32 ], [ %93, %100 ]\n')
    ir = frt.replace_exact(ir, '  %47 = phi float [ %44, %32 ], [ %96, %100 ]\n',
                           '  %47 = phi float [ %cb.i44, %32 ], [ %96, %100 ]\n')
    ir = frt.replace_exact(ir, '  %48 = phi float [ 1.000000e+00, %32 ], [ %97, %100 ]\n',
                           '  %48 = phi float [ %cb.i48, %32 ], [ %97, %100 ]\n')
    # every neighbour rejected (total weight 0): "lit" instead of a division by zero
    ir = frt.replace_exact(
        ir,
        '  %104 = fdiv fast float 1.000000e+00, %97\n  %105 = fmul fast float %104, %93\n',
        '  %cb.w0 = fcmp fast ole float %97, 0.000000e+00\n'
        '  %cb.wd = select i1 %cb.w0, float 1.000000e+00, float %97\n'
        '  %104 = fdiv fast float 1.000000e+00, %cb.wd\n'
        '  %cb.105 = fmul fast float %104, %93\n'
        '  %105 = select i1 %cb.w0, float 1.000000e+00, float %cb.105\n')
    return ir


def main() -> int:
    frt = _frt()
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--cache', type=Path, default=frt.DEFAULT_CACHE, help='Cyberpunk 2077 staticshader_final.cache')
    p.add_argument('--out', type=Path, default=ROOT / 'src/Shaders/stereo_rt', help='Output stereo_rt directory')
    args = p.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    data = args.cache.read_bytes()
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        raw = find_in_cache(data, RAYGEN)
        signed = srt.replace_dxil(raw, ham.assemble(patch_raygen(ham.disassemble(raw, work)), work))
        if dc.dxil_hash(signed) != signed[4:20]:
            raise RuntimeError(f'DXIL container hash mismatch for {RAYGEN}')
        (args.out / f'{RAYGEN}.dxil').write_bytes(signed)
        print(f'OK DXR {RAYGEN}: {len(raw)} -> {len(signed)} B')
        raw = find_in_cache(data, PASS1)
        ir = patch_pass1(frt.patch_local_shadow_pass1(ham.disassemble(raw, work)))
        signed = ham.assemble(ir, work)
        if dc.dxil_hash(signed) != signed[4:20]:
            raise RuntimeError(f'DXIL container hash mismatch for {PASS1}')
        (args.out / f'{PASS1}.dxil').write_bytes(signed)
        print(f'OK CS  {PASS1}: {len(raw)} -> {len(signed)} B')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
