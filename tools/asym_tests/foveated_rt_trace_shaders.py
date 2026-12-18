"""Layer eye-tracked foveation onto Cyberpunk 2077 2.51's DXR RayGens and LocalShadow filters
via the shared 3312-byte (3300 B DXIL) gCommonConstants / %SHARED (cb6) extended to 3328 bytes (row 207):
  - 7109222edec1f60a : rgs_reflection_opaque_main  (RenderRayTracedReflections, layered on stereo_rt)
  - 8c19771b034a6916 : rgs_reflection_opaque_main  (permutation #2, layered on stereo_rt)
  - 64a1074be946ecf9 : rgs_reflection_transparent_main (transparent reflections, layered on stereo_rt)
  - 2a1c588e63d2a5d2 : rgs_diffuse_main            (RenderRayTracedAmbientOcclusion / Diffuse GI)
  - 3ed0bd4a1957e0cc : FilterRayTracedLocalShadow  Pass 1 (3x3 bilateral + blocker distance)
  - 652db2d6618650db : FilterRayTracedLocalShadow  Pass 2 (8-tap rotated Poisson penumbra blur)

Note: rgs_shadow_main (500440b491ec2e35 / b1437e17a2ee831f) is intentionally NOT patched — skipping
primary/secondary RT shadow traces or capping sun-shadow TMax returns unoccluded light and creates
visible sunlit cutout rings in shaded outdoor/plaza scenes (caught in multi-scene sweep on ManualSave-4/5).
The LOCAL-light shadow RayGen 9487cc6fab9a6e76 is patched by shadow_checker_shaders.py (off unless
xr_shadow_checker is set): skipped pixels are not left unoccluded but rebuilt by the pass-1 filter below.

All 6 shaders bind the exact same 3300-byte DXIL RaytracingCommonConstants at cb6 (uploaded as 3312 B / 0xCF0
by CbUpload; 256B page = 3328 B). We extend cb6 to 3328 B and read live per-eye foveation parameters from cb6[207]:
  cb6[207].x : packed eye gaze UV       (u_u16 | (v_u16 << 16)), 0..65535 -> [0, 1]
  cb6[207].y : packed radial thresholds (r_in_u16 | (r_out_u16 << 16)), 0..65535 -> [0, 1]
  cb6[207].z : (0x46525400 | mode)      ("FRT\\0" | mode)
               mode 0 = off (100% bit-exact native)
               mode 1 = Balanced
               mode 2 = High
  cb6[207].w : 0 (reserved)

Without the 0x46525400 magic tag in cb6[207].z, mode defaults to 0 (bit-exact native).
All DXR libraries preserve their original RDAT / root-signature chunks via stereo_rt_shaders.replace_dxil().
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
sys.path.insert(0, str(HERE))
import ham_shaders as ham  # noqa: E402
import dxil_container as dc  # noqa: E402
import stereo_rt_shaders as srt  # noqa: E402

TAG_HI24 = 0x46525400  # "FRT\0"

DEFAULT_CACHE = Path(r'C:\Program Files (x86)\Steam\steamapps\common\Cyberpunk 2077\engine\staticshader_final.cache')

# Exact byte (offset, length) in Cyberpunk 2077 2.51 staticshader_final.cache:
CACHE_SHADERS = {
    '7109222edec1f60a': (1848442, 33536),
    '8c19771b034a6916': (15485132, 34504),
    '64a1074be946ecf9': (11417216, 29284),
    '2a1c588e63d2a5d2': (11355157, 12104),
    '3ed0bd4a1957e0cc': (546613, 3652),
    '652db2d6618650db': (8070606, 5960),
    '9487cc6fab9a6e76': (15146320, 14708),  # rgs_shadow_main, local lights (shadow_checker_shaders.py)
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


def verify_source_dxbc(raw: bytes, expected_hash: str, origin: str) -> None:
    if len(raw) < 32 or raw[:4] != b'DXBC':
        raise ValueError(f'{origin}: slice for {expected_hash} is not a DXBC container ({len(raw)} B)')
    actual = f'{ham.fnv1a(raw):016x}'
    if actual != expected_hash:
        raise ValueError(
            f'{origin}: FNV-1a mismatch for {expected_hash} (got {actual}, {len(raw)} B) '
            '— cache offsets or source file do not match Patch 2.51'
        )


def ensure_decl(ir: str, needle: str, decl: str) -> str:
    if needle in ir:
        return ir
    m = re.search(r'^declare ', ir, re.MULTILINE)
    if not m:
        raise ValueError(f'Could not find declare section while inserting {needle}')
    return ir[:m.start()] + decl + '\n\n' + ir[m.start():]


def ensure_cbuf_i32_decl(ir: str) -> str:
    if '%dx.types.CBufRet.i32 = type' not in ir:
        m = re.search(r'^%dx\.types\.CBufRet\.f32 = type [^\n]+\n', ir, re.MULTILINE)
        if not m:
            raise ValueError('Could not find %dx.types.CBufRet.f32 type declaration')
        ir = ir[:m.end()] + '%dx.types.CBufRet.i32 = type { i32, i32, i32, i32 }\n' + ir[m.end():]
    return ensure_decl(
        ir,
        '@dx.op.cbufferLoadLegacy.i32',
        '; Function Attrs: nounwind readonly\ndeclare %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32, %dx.types.Handle, i32) #1',
    )


def ensure_binary_f32_decl(ir: str) -> str:
    return ensure_decl(
        ir,
        '@dx.op.binary.f32',
        '; Function Attrs: nounwind readnone\ndeclare float @dx.op.binary.f32(i32, float, float) #0',
    )


def grow_cb6_3300_to_3328(ir: str, wrapper_name: str) -> str:
    """Grow cb6 (%gCommonConstants or %SHARED) from 3300 -> 3328 B so row 207 (bytes 3312..3327) is valid."""
    ir = ensure_cbuf_i32_decl(ir)
    ir = replace_exact(
        ir,
        f'%{wrapper_name} = type {{ %struct.RaytracingCommonConstants }}\n',
        f'%{wrapper_name} = type {{ %struct.RaytracingCommonConstants, <4 x i32> }}\n',
    )
    ir = replace_exact(ir, ', i32 0, i32 6, i32 1, i32 3300, null}', ', i32 0, i32 6, i32 1, i32 3328, null}')
    return ir


def emit_cb207_eval(
    cb_handle: str,
    px: str,
    py: str,
    inv_w: str,
    inv_h: str,
    block_shift: int = 3,
) -> str:
    """Emit warp-coherent block-center evaluation of (%fov.mode, %fov.m1, %fov.m2, %fov.mid, %fov.out)
    from cb6[207]. Uses block_shift=3 (8x8) for DXR RayGens and block_shift=4 (16x16) for 16x16 CS."""
    inv_u16 = flt(1.0 / 65535.0)
    mask = s32(-(1 << block_shift))
    half = 1 << (block_shift - 1)
    return '\n'.join([
        f'  %fov.r207 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {cb_handle}, i32 207)',
        '  %fov.gp = extractvalue %dx.types.CBufRet.i32 %fov.r207, 0',
        '  %fov.rad = extractvalue %dx.types.CBufRet.i32 %fov.r207, 1',
        '  %fov.ctl = extractvalue %dx.types.CBufRet.i32 %fov.r207, 2',
        '  %fov.tag = and i32 %fov.ctl, -256',
        f'  %fov.tag_ok = icmp eq i32 %fov.tag, {s32(TAG_HI24)}',
        '  %fov.raw_mode = and i32 %fov.ctl, 255',
        '  %fov.mode = select i1 %fov.tag_ok, i32 %fov.raw_mode, i32 0',
        '  %fov.m1 = icmp eq i32 %fov.mode, 1',
        '  %fov.m2 = icmp uge i32 %fov.mode, 2',
        f'  %fov.bx0 = and i32 {px}, {mask}',
        f'  %fov.by0 = and i32 {py}, {mask}',
        f'  %fov.bx = add i32 %fov.bx0, {half}',
        f'  %fov.by = add i32 %fov.by0, {half}',
        '  %fov.bxf = uitofp i32 %fov.bx to float',
        '  %fov.byf = uitofp i32 %fov.by to float',
        f'  %fov.u = fmul fast float %fov.bxf, {inv_w}',
        f'  %fov.v = fmul fast float %fov.byf, {inv_h}',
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


def patch_reflection_lib(
    ir: str,
    *,
    biased: bool,
    inv_anchor: str,
    cb_h: str,
    px: str,
    py: str,
    inv_w: str,
    inv_h: str,
    tr1_old: str,
    tr1_new: str,
    ll_old: str,
    ll_new: str,
) -> str:
    """Apply upstream stereo_rt (eye_origin + fog_origin), then layer cb6[207] foveated primary
    reflection TMax scaling (clamped >= TMin=1e-6) and peripheral local-light-loop skip.

    Note: Secondary sun-visibility shadow TraceRay inside reflections is intentionally NOT skipped —
    skipping it causes the reflection shader to assume every hit point sees the sun unoccluded, which
    makes shaded surrounding buildings reflect as sunlit in daytime canyon scenes (ManualSave-5)."""
    ir, _ = srt.fog_origin(srt.eye_origin(ir, 1.0, biased))
    ir = grow_cb6_3300_to_3328(ir, 'gCommonConstants')
    ir = ensure_binary_f32_decl(ir)

    fov_eval = emit_cb207_eval(cb_h, px, py, inv_w, inv_h, block_shift=3)
    fov_flags = '\n'.join([
        fov_eval,
        # TMax scale: mode 0 -> 1.0; mode 1 -> mid 0.40, out 0.20; mode 2 -> mid 0.30, out 0.12
        f'  %fov.s1a = select i1 %fov.mid, float {flt(0.40)}, float 1.000000e+00',
        f'  %fov.s1 = select i1 %fov.out, float {flt(0.20)}, float %fov.s1a',
        f'  %fov.s2a = select i1 %fov.mid, float {flt(0.30)}, float 1.000000e+00',
        f'  %fov.s2 = select i1 %fov.out, float {flt(0.12)}, float %fov.s2a',
        '  %fov.sa = select i1 %fov.m1, float %fov.s1, float 1.000000e+00',
        '  %fov.tmax_s = select i1 %fov.m2, float %fov.s2, float %fov.sa',
        # Skip reflected-hit local-light loop: mode 1: outer ring; mode 2: mid + outer rings
        '  %fov.sk1 = and i1 %fov.m1, %fov.out',
        '  %fov.sk2 = and i1 %fov.m2, %fov.mid',
        '  %fov.skip_sec = or i1 %fov.sk1, %fov.sk2',
        '  %fov.run_sec = xor i1 %fov.skip_sec, true',
    ]) + '\n'
    ir = replace_exact(ir, inv_anchor, inv_anchor + fov_flags)
    ir = replace_exact(ir, tr1_old, tr1_new)
    ir = replace_exact(ir, ll_old, ll_new)
    return ir


def patch_rgs_reflection_opaque_a(ir: str) -> str:
    """7109222edec1f60a: rgs_reflection_opaque_main + stereo_rt + foveated TMax & local-light loop."""
    return patch_reflection_lib(
        ir,
        biased=True,
        inv_anchor='  %215 = extractvalue %dx.types.CBufRet.f32 %213, 3\n',
        cb_h='%33', px='%49', py='%39', inv_w='%214', inv_h='%215',
        tr1_old=(
            '  %573 = extractvalue %dx.types.CBufRet.f32 %572, 1\n'
            '  %574 = call %dx.types.Handle @dx.op.createHandleForLib.struct.RaytracingAccelerationStructure(i32 160, %struct.RaytracingAccelerationStructure %14)  ; CreateHandleForLib(Resource)\n'
            '  call void @dx.op.traceRay.struct.Payload(i32 157, %dx.types.Handle %574, i32 16, i32 129, i32 1, i32 1, i32 0, float %315, float %316, float %317, float 0x3EB0C6F7A0000000, float %519, float %520, float %521, float %573, %struct.Payload* nonnull %32)'
        ),
        tr1_new=(
            '  %573 = extractvalue %dx.types.CBufRet.f32 %572, 1\n'
            '  %fov.tmax1_raw = fmul fast float %573, %fov.tmax_s\n'
            '  %fov.tmax1 = call float @dx.op.binary.f32(i32 35, float %fov.tmax1_raw, float 0x3EB0C6F7A0000000)  ; FMax(a,b)\n'
            '  %574 = call %dx.types.Handle @dx.op.createHandleForLib.struct.RaytracingAccelerationStructure(i32 160, %struct.RaytracingAccelerationStructure %14)  ; CreateHandleForLib(Resource)\n'
            '  call void @dx.op.traceRay.struct.Payload(i32 157, %dx.types.Handle %574, i32 16, i32 129, i32 1, i32 1, i32 0, float %315, float %316, float %317, float 0x3EB0C6F7A0000000, float %519, float %520, float %521, float %fov.tmax1, %struct.Payload* nonnull %32)'
        ),
        ll_old='  br i1 %2154, label %2155, label %2476\n',
        ll_new='  %fov.ll_go = and i1 %2154, %fov.run_sec\n  br i1 %fov.ll_go, label %2155, label %2476\n',
    )


def patch_rgs_reflection_opaque_b(ir: str) -> str:
    """8c19771b034a6916: rgs_reflection_opaque_main permutation #2 + stereo_rt + foveated TMax & local-light loop."""
    return patch_reflection_lib(
        ir,
        biased=True,
        inv_anchor='  %245 = extractvalue %dx.types.CBufRet.f32 %243, 3\n',
        cb_h='%29', px='%49', py='%50', inv_w='%244', inv_h='%245',
        tr1_old=(
            '  %604 = extractvalue %dx.types.CBufRet.f32 %603, 1\n'
            '  %605 = call %dx.types.Handle @dx.op.createHandleForLib.struct.RaytracingAccelerationStructure(i32 160, %struct.RaytracingAccelerationStructure %11)  ; CreateHandleForLib(Resource)\n'
            '  call void @dx.op.traceRay.struct.Payload(i32 157, %dx.types.Handle %605, i32 16, i32 129, i32 1, i32 1, i32 0, float %345, float %346, float %347, float 0x3EB0C6F7A0000000, float %550, float %551, float %552, float %604, %struct.Payload* nonnull %28)'
        ),
        tr1_new=(
            '  %604 = extractvalue %dx.types.CBufRet.f32 %603, 1\n'
            '  %fov.tmax1_raw = fmul fast float %604, %fov.tmax_s\n'
            '  %fov.tmax1 = call float @dx.op.binary.f32(i32 35, float %fov.tmax1_raw, float 0x3EB0C6F7A0000000)  ; FMax(a,b)\n'
            '  %605 = call %dx.types.Handle @dx.op.createHandleForLib.struct.RaytracingAccelerationStructure(i32 160, %struct.RaytracingAccelerationStructure %11)  ; CreateHandleForLib(Resource)\n'
            '  call void @dx.op.traceRay.struct.Payload(i32 157, %dx.types.Handle %605, i32 16, i32 129, i32 1, i32 1, i32 0, float %345, float %346, float %347, float 0x3EB0C6F7A0000000, float %550, float %551, float %552, float %fov.tmax1, %struct.Payload* nonnull %28)'
        ),
        ll_old='  br i1 %2185, label %2186, label %2507\n',
        ll_new='  %fov.ll_go = and i1 %2185, %fov.run_sec\n  br i1 %fov.ll_go, label %2186, label %2507\n',
    )


def patch_rgs_reflection_transparent(ir: str) -> str:
    """64a1074be946ecf9: rgs_reflection_transparent_main + stereo_rt + foveated TMax & local-light loop.
    Foveation evaluation is inserted inside ; <label>:74 (after transparent-depth early-out) so opaque pixels
    never pay cb6[207] load / radial ALU."""
    return patch_reflection_lib(
        ir,
        biased=False,
        inv_anchor='; <label>:74                                      ; preds = %0\n',
        cb_h='%30', px='%35', py='%36', inv_w='%42', inv_h='%43',
        tr1_old=(
            '  %157 = extractvalue %dx.types.CBufRet.f32 %156, 1\n'
            '  %158 = call %dx.types.Handle @dx.op.createHandleForLib.struct.RaytracingAccelerationStructure(i32 160, %struct.RaytracingAccelerationStructure %12)  ; CreateHandleForLib(Resource)\n'
            '  call void @dx.op.traceRay.struct.Payload(i32 157, %dx.types.Handle %158, i32 16, i32 129, i32 1, i32 1, i32 0, float %141, float %142, float %143, float 0x3EB0C6F7A0000000, float %149, float %150, float %151, float %157, %struct.Payload* nonnull %28)'
        ),
        tr1_new=(
            '  %157 = extractvalue %dx.types.CBufRet.f32 %156, 1\n'
            '  %fov.tmax1_raw = fmul fast float %157, %fov.tmax_s\n'
            '  %fov.tmax1 = call float @dx.op.binary.f32(i32 35, float %fov.tmax1_raw, float 0x3EB0C6F7A0000000)  ; FMax(a,b)\n'
            '  %158 = call %dx.types.Handle @dx.op.createHandleForLib.struct.RaytracingAccelerationStructure(i32 160, %struct.RaytracingAccelerationStructure %12)  ; CreateHandleForLib(Resource)\n'
            '  call void @dx.op.traceRay.struct.Payload(i32 157, %dx.types.Handle %158, i32 16, i32 129, i32 1, i32 1, i32 0, float %141, float %142, float %143, float 0x3EB0C6F7A0000000, float %149, float %150, float %151, float %fov.tmax1, %struct.Payload* nonnull %28)'
        ),
        ll_old='  br i1 %1736, label %1737, label %2058\n',
        ll_new='  %fov.ll_go = and i1 %1736, %fov.run_sec\n  br i1 %fov.ll_go, label %1737, label %2058\n',
    )


def patch_rgs_diffuse(ir: str) -> str:
    """2a1c588e63d2a5d2: rgs_diffuse_main (RenderRayTracedAmbientOcclusion / Diffuse GI): unbiased 1-spp cap
    in mid/outer rings when engine requests > 1 spp. Evaluated after bounds & sky early-outs (inside %59).
    Note: TMax is intentionally NOT shortened — shortening diffuse sky-occlusion TMax causes rays under
    tall buildings or overpasses to miss early and leak bright sky radiance into shaded matte surfaces."""
    ir = grow_cb6_3300_to_3328(ir, 'gCommonConstants')

    # Insert right after %251 = cb6[75].x (engine spp) inside %59 (after bounds & sky early-outs; dominates loop & norm).
    anchor = '  %251 = extractvalue %dx.types.CBufRet.f32 %250, 0\n'
    fov_eval = emit_cb207_eval('%10', '%40', '%41', '%fov.iw', '%fov.ih', block_shift=3)
    fov_block = '\n'.join([
        '  %fov.iw = extractvalue %dx.types.CBufRet.f32 %43, 2',
        '  %fov.ih = extractvalue %dx.types.CBufRet.f32 %43, 3',
        fov_eval,
        # Cap sample count to 1 spp in outer (mode 1) or mid+outer (mode 2) ONLY when engine requests > 1 spp.
        '  %fov.c1 = and i1 %fov.m1, %fov.out',
        '  %fov.c2 = and i1 %fov.m2, %fov.mid',
        '  %fov.want_cap = or i1 %fov.c1, %fov.c2',
        '  %fov.gt1 = fcmp fast ogt float %251, 1.000000e+00',
        '  %fov.cap1 = and i1 %fov.want_cap, %fov.gt1',
    ]) + '\n'
    ir = replace_exact(ir, anchor, anchor + fov_block)

    # Cap sample loop (%404) to 1.0 when %fov.cap1 is true, and adjust post-loop normalization (%417) to 1.0.
    loop_old = (
        '  %404 = extractvalue %dx.types.CBufRet.f32 %403, 0\n'
        '  %405 = fcmp fast olt float %402, %404\n'
    )
    loop_new = (
        '  %404 = extractvalue %dx.types.CBufRet.f32 %403, 0\n'
        '  %fov.spp = select i1 %fov.cap1, float 1.000000e+00, float %404\n'
        '  %405 = fcmp fast olt float %402, %fov.spp\n'
    )
    ir = replace_exact(ir, loop_old, loop_new)

    norm_old = (
        '  %417 = extractvalue %dx.types.CBufRet.f32 %416, 1\n'
        '  %418 = fmul fast float %417, %408\n'
        '  %419 = fmul fast float %417, %409\n'
        '  %420 = fmul fast float %417, %410\n'
    )
    norm_new = (
        '  %fov.spp0 = extractvalue %dx.types.CBufRet.f32 %416, 0\n'
        '  %fov.inv0 = extractvalue %dx.types.CBufRet.f32 %416, 1\n'
        '  %fov.inv1 = fmul fast float %fov.inv0, %fov.spp0\n'
        '  %417 = select i1 %fov.cap1, float %fov.inv1, float %fov.inv0\n'
        '  %418 = fmul fast float %417, %408\n'
        '  %419 = fmul fast float %417, %409\n'
        '  %420 = fmul fast float %417, %410\n'
    )
    ir = replace_exact(ir, norm_old, norm_new)
    return ir


def patch_local_shadow_pass1(ir: str) -> str:
    """3ed0bd4a1957e0cc: FilterRayTracedLocalShadow Pass 1: skip 3x3 bilateral loop outside fovea while
    preserving center distance-based shadow fade ((lightFlags & 0x8000) == 0) and emitting blockerDist=0.0
    (auto-bypasses Pass 2). Evaluated inside %25 (after sky & numLights==0 early-outs, outside light loop)."""
    ir = grow_cb6_3300_to_3328(ir, 'SHARED')

    anchor = '; <label>:25                                      ; preds = %11\n'
    fov_eval = emit_cb207_eval('%5', '%6', '%7', '%fov.iw', '%fov.ih', block_shift=4)
    fov_block = '\n'.join([
        '  %fov.r58 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 58)',
        '  %fov.iw = extractvalue %dx.types.CBufRet.f32 %fov.r58, 2',
        '  %fov.ih = extractvalue %dx.types.CBufRet.f32 %fov.r58, 3',
        fov_eval,
        '  %fov.sk1 = and i1 %fov.m1, %fov.out',
        '  %fov.sk2 = and i1 %fov.m2, %fov.mid',
        '  %fov.skip = or i1 %fov.sk1, %fov.sk2',
        '  %fov.run3x3 = xor i1 %fov.skip, true',
    ]) + '\n'
    ir = replace_exact(ir, anchor, anchor + fov_block)

    old_br = (
        '  %43 = select i1 %42, float 0.000000e+00, float 1.000000e+00\n'
        '  %44 = select i1 %42, float %29, float 0.000000e+00\n'
        '  br label %45\n'
    )
    new_br = '\n'.join([
        '  %43 = select i1 %42, float 0.000000e+00, float 1.000000e+00',
        '  %44 = select i1 %42, float %29, float 0.000000e+00',
        '  br i1 %fov.run3x3, label %45, label %fov.skip3',
        '',
        'fov.skip3:                                        ; preds = %32',
        '  %fov.fd0 = fmul fast float %29, %41',
        '  %fov.fd1 = call float @dx.op.unary.f32(i32 7, float %fov.fd0)  ; Saturate(value)',
        '  %fov.fd2 = fmul fast float %fov.fd1, %fov.fd1',
        '  %fov.fd3 = select i1 %42, float %fov.fd2, float 1.000000e+00',
        '  %fov.sh = select i1 %38, float %fov.fd3, float %43',
        '  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %1, i32 %6, i32 %7, i32 %27, float %fov.sh, float 0.000000e+00, float %fov.sh, float %fov.sh, i8 15)  ; TextureStore(srv,coord0,coord1,coord2,value0,value1,value2,value3,mask)',
        '  br label %107',
    ]) + '\n'
    ir = replace_exact(ir, old_br, new_br)
    return ir


def patch_local_shadow_pass2(ir: str) -> str:
    """652db2d6618650db: FilterRayTracedLocalShadow Pass 2: in Balanced (mode 1) mid-ring, stride the 8-tap
    Poisson loop by 2 ({0, 2, 4, 6} spanning all 4 quadrants) instead of truncating 0..3 (which sits in a
    single half-plane and causes frame-to-frame shadow swimming). Mode 1 outer and Mode 2 mid+outer are
    already auto-bypassed by Pass 1's blockerDist=0.0. Evaluated inside %141 (after numLights & blockerDist)."""
    ir = grow_cb6_3300_to_3328(ir, 'SHARED')

    anchor = '; <label>:141                                     ; preds = %134\n'
    fov_eval = emit_cb207_eval('%6', '%7', '%8', '%18', '%19', block_shift=4)
    fov_block = '\n'.join([
        fov_eval,
        '  %fov.half = and i1 %fov.m1, %fov.mid',
        '  %fov.stride = select i1 %fov.half, i32 2, i32 1',
    ]) + '\n'
    ir = replace_exact(ir, anchor, anchor + fov_block)

    ir = replace_exact(
        ir,
        '  %393 = add nuw nsw i32 %290, 1\n',
        '  %393 = add nuw nsw i32 %290, %fov.stride\n',
    )
    return ir


def load_raw(h: str, args: argparse.Namespace, cache_bytes: bytes | None) -> bytes:
    if args.source is not None:
        src_path = args.source / f'{h}.dxil'
        if not src_path.exists():
            raise FileNotFoundError(f'Missing source shader: {src_path}')
        raw = src_path.read_bytes()
        verify_source_dxbc(raw, h, str(src_path))
        return raw
    off, sz = CACHE_SHADERS[h]
    raw = cache_bytes[off:off + sz]
    if len(raw) != sz:
        raise ValueError(f'{args.cache}: truncated slice for {h} ({len(raw)} != {sz})')
    verify_source_dxbc(raw, h, f'{args.cache}@{off}')
    return raw


def main() -> int:
    import shadow_checker_shaders as shadow_checker  # foveated RT local shadows (xr_shadow_checker)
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
    p.add_argument('--out', type=Path, default=ROOT / 'src/Shaders/stereo_rt', help='Output stereo_rt directory')
    args = p.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)

    cache_bytes = None if args.source is not None else args.cache.read_bytes()
    dxr_patchers = {
        '7109222edec1f60a': patch_rgs_reflection_opaque_a,
        '8c19771b034a6916': patch_rgs_reflection_opaque_b,
        '64a1074be946ecf9': patch_rgs_reflection_transparent,
        '2a1c588e63d2a5d2': patch_rgs_diffuse,
        '9487cc6fab9a6e76': shadow_checker.patch_raygen,
    }
    cs_patchers = {
        '3ed0bd4a1957e0cc': lambda ir: shadow_checker.patch_pass1(patch_local_shadow_pass1(ir)),
        '652db2d6618650db': patch_local_shadow_pass2,
    }

    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        for h, fn in dxr_patchers.items():
            raw = load_raw(h, args, cache_bytes)
            ir = ham.disassemble(raw, work)
            patched = fn(ir)
            rebuilt = ham.assemble(patched, work)
            signed = srt.replace_dxil(raw, rebuilt)
            if dc.dxil_hash(signed) != signed[4:20]:
                raise RuntimeError(f'DXIL container hash mismatch for {h}')
            out_path = args.out / f'{h}.dxil'
            out_path.write_bytes(signed)
            print(f'OK DXR {h}: {len(raw)} -> {len(signed)} B (RDAT preserved, validated & signed) -> {out_path}')

        for h, fn in cs_patchers.items():
            raw = load_raw(h, args, cache_bytes)
            ir = ham.disassemble(raw, work)
            patched = fn(ir)
            signed = ham.assemble(patched, work)
            if dc.dxil_hash(signed) != signed[4:20]:
                raise RuntimeError(f'DXIL container hash mismatch for {h}')
            out_path = args.out / f'{h}.dxil'
            out_path.write_bytes(signed)
            print(f'OK CS  {h}: {len(raw)} -> {len(signed)} B (validated & signed) -> {out_path}')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
