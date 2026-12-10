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
}
COMPUTE_SHADERS = (
    '3ed0bd4a1957e0cc',
    '652db2d6618650db',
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


def grow_cb6_3300_to_3328(ir: str, wrapper_name: str) -> str:
    """Grow cb6 (%gCommonConstants or %SHARED) from 3300 -> 3328 B so row 207 (bytes 3312..3327) is valid."""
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
    """Emit block-uniform (8x8 for DXR, 16x16 for CS) evaluation of (%fov.mode, %fov.mid, %fov.out) from cb6[207]."""
    inv_u16 = flt(1.0 / 65535.0)
    mask = -(1 << block_shift)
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
        f'  %fov.bx = and i32 {px}, {mask}',
        f'  %fov.by = and i32 {py}, {mask}',
        f'  %fov.cx = add i32 %fov.bx, {half}',
        f'  %fov.cy = add i32 %fov.by, {half}',
        '  %fov.cxf = sitofp i32 %fov.cx to float',
        '  %fov.cyf = sitofp i32 %fov.cy to float',
        f'  %fov.u = fmul fast float %fov.cxf, {inv_w}',
        f'  %fov.v = fmul fast float %fov.cyf, {inv_h}',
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
    """Shared patcher for RT reflection libraries: stereo_rt eye_origin+fog_origin + foveated TMax & local-light loop.
    Note: secondary sun-shadow TraceRay #3 is intentionally kept active — forcing sun visibility to 1.0
    makes shaded surrounding buildings reflect as sunlit in daytime canyon scenes (ManualSave-5)."""
    ir, _ = srt.fog_origin(srt.eye_origin(ir, 1.0, biased))
    ir = grow_cb6_3300_to_3328(ir, 'gCommonConstants')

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


def patch_577c(ir: str) -> str:
    """rgs_reflection_opaque_main: stereo_rt eye_origin+fog_origin + foveated TMax & local-light loop."""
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
            '  %fov.tmax1 = fmul fast float %573, %fov.tmax_s\n'
            '  %574 = call %dx.types.Handle @dx.op.createHandleForLib.struct.RaytracingAccelerationStructure(i32 160, %struct.RaytracingAccelerationStructure %14)  ; CreateHandleForLib(Resource)\n'
            '  call void @dx.op.traceRay.struct.Payload(i32 157, %dx.types.Handle %574, i32 16, i32 129, i32 1, i32 1, i32 0, float %315, float %316, float %317, float 0x3EB0C6F7A0000000, float %519, float %520, float %521, float %fov.tmax1, %struct.Payload* nonnull %32)'
        ),
        ll_old='  br i1 %2154, label %2155, label %2476\n',
        ll_new='  %fov.ll_go = and i1 %2154, %fov.run_sec\n  br i1 %fov.ll_go, label %2155, label %2476\n',
    )


def patch_d657(ir: str) -> str:
    """rgs_reflection_opaque_main permutation #2: stereo_rt eye_origin+fog_origin + foveated TMax & local-light loop."""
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
            '  %fov.tmax1 = fmul fast float %604, %fov.tmax_s\n'
            '  %605 = call %dx.types.Handle @dx.op.createHandleForLib.struct.RaytracingAccelerationStructure(i32 160, %struct.RaytracingAccelerationStructure %11)  ; CreateHandleForLib(Resource)\n'
            '  call void @dx.op.traceRay.struct.Payload(i32 157, %dx.types.Handle %605, i32 16, i32 129, i32 1, i32 1, i32 0, float %345, float %346, float %347, float 0x3EB0C6F7A0000000, float %550, float %551, float %552, float %fov.tmax1, %struct.Payload* nonnull %28)'
        ),
        ll_old='  br i1 %2185, label %2186, label %2507\n',
        ll_new='  %fov.ll_go = and i1 %2185, %fov.run_sec\n  br i1 %fov.ll_go, label %2186, label %2507\n',
    )


def patch_7c98(ir: str) -> str:
    """rgs_reflection_transparent_main: stereo_rt eye_origin+fog_origin + foveated TMax & local-light loop."""
    return patch_reflection_lib(
        ir,
        biased=False,
        inv_anchor='  %43 = extractvalue %dx.types.CBufRet.f32 %41, 3\n',
        cb_h='%30', px='%35', py='%36', inv_w='%42', inv_h='%43',
        tr1_old=(
            '  %157 = extractvalue %dx.types.CBufRet.f32 %156, 1\n'
            '  %158 = call %dx.types.Handle @dx.op.createHandleForLib.struct.RaytracingAccelerationStructure(i32 160, %struct.RaytracingAccelerationStructure %12)  ; CreateHandleForLib(Resource)\n'
            '  call void @dx.op.traceRay.struct.Payload(i32 157, %dx.types.Handle %158, i32 16, i32 129, i32 1, i32 1, i32 0, float %141, float %142, float %143, float 0x3EB0C6F7A0000000, float %149, float %150, float %151, float %157, %struct.Payload* nonnull %28)'
        ),
        tr1_new=(
            '  %157 = extractvalue %dx.types.CBufRet.f32 %156, 1\n'
            '  %fov.tmax1 = fmul fast float %157, %fov.tmax_s\n'
            '  %158 = call %dx.types.Handle @dx.op.createHandleForLib.struct.RaytracingAccelerationStructure(i32 160, %struct.RaytracingAccelerationStructure %12)  ; CreateHandleForLib(Resource)\n'
            '  call void @dx.op.traceRay.struct.Payload(i32 157, %dx.types.Handle %158, i32 16, i32 129, i32 1, i32 1, i32 0, float %141, float %142, float %143, float 0x3EB0C6F7A0000000, float %149, float %150, float %151, float %fov.tmax1, %struct.Payload* nonnull %28)'
        ),
        ll_old='  br i1 %1736, label %1737, label %2058\n',
        ll_new='  %fov.ll_go = and i1 %1736, %fov.run_sec\n  br i1 %fov.ll_go, label %1737, label %2058\n',
    )


def patch_b761(ir: str) -> str:
    """rgs_diffuse_main (RenderRayTracedAmbientOcclusion / Diffuse GI): unbiased 1-spp cap in mid/outer rings.
    Note: TMax is intentionally NOT shortened — shortening diffuse sky-occlusion TMax causes rays under
    tall buildings or overpasses to miss early and leak bright sky radiance into shaded matte surfaces."""
    ir = grow_cb6_3300_to_3328(ir, 'gCommonConstants')

    # Insert foveation eval right after %45 = cb6[58].y (extract invW/invH from %43).
    anchor = '  %45 = extractvalue %dx.types.CBufRet.f32 %43, 1\n'
    fov_eval = emit_cb207_eval('%10', '%40', '%41', '%fov.iw', '%fov.ih', block_shift=3)
    fov_block = '\n'.join([
        '  %fov.iw = extractvalue %dx.types.CBufRet.f32 %43, 2',
        '  %fov.ih = extractvalue %dx.types.CBufRet.f32 %43, 3',
        fov_eval,
        # Cap sample count to 1 spp in outer (mode 1) or mid+outer (mode 2) when engine requests > 1 spp.
        '  %fov.c1 = and i1 %fov.m1, %fov.out',
        '  %fov.c2 = and i1 %fov.m2, %fov.mid',
        '  %fov.cap1 = or i1 %fov.c1, %fov.c2',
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


def patch_3ed0(ir: str) -> str:
    """FilterRayTracedLocalShadow Pass 1: skip 3x3 bilateral loop & emit blockerDist=0.0 (auto-bypasses Pass 2!)."""
    ir = grow_cb6_3300_to_3328(ir, 'SHARED')

    # Ensure CBufRet.i32 + cbufferLoadLegacy.i32 are declared if absent (3ed0 already loads cb6[81] as i32, verify!).
    anchor = '  %7 = call i32 @dx.op.threadId.i32(i32 93, i32 1)  ; ThreadId(component)\n'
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
        '  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %1, i32 %6, i32 %7, i32 %27, float %43, float 0.000000e+00, float %43, float %43, i8 15)  ; TextureStore(srv,coord0,coord1,coord2,value0,value1,value2,value3,mask)',
        '  br label %107',
    ]) + '\n'
    ir = replace_exact(ir, old_br, new_br)
    return ir


def patch_652d(ir: str) -> str:
    """FilterRayTracedLocalShadow Pass 2: halve 8-tap Poisson loop to 4 taps in mid ring (outer already auto-bypassed by Pass 1)."""
    ir = grow_cb6_3300_to_3328(ir, 'SHARED')

    anchor = '  %19 = extractvalue %dx.types.CBufRet.f32 %17, 3\n'
    fov_eval = emit_cb207_eval('%6', '%7', '%8', '%18', '%19', block_shift=4)
    fov_block = '\n'.join([
        fov_eval,
        '  %fov.on = icmp ne i32 %fov.mode, 0',
        '  %fov.half = and i1 %fov.on, %fov.mid',
        '  %fov.taps = select i1 %fov.half, i32 4, i32 8',
    ]) + '\n'
    ir = replace_exact(ir, anchor, anchor + fov_block)

    ir = replace_exact(
        ir,
        '  %394 = icmp eq i32 %393, 8\n',
        '  %394 = icmp eq i32 %393, %fov.taps\n',
    )
    return ir


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--cache', type=Path, default=DEFAULT_CACHE, help='Cyberpunk 2077 staticshader_final.cache')
    p.add_argument('--out', type=Path, default=ROOT / 'src/Shaders/stereo_rt', help='Output stereo_rt directory')
    args = p.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)

    cache_bytes = args.cache.read_bytes()
    dxr_patchers = {
        '7109222edec1f60a': patch_577c,
        '8c19771b034a6916': patch_d657,
        '64a1074be946ecf9': patch_7c98,
        '2a1c588e63d2a5d2': patch_b761,
    }
    cs_patchers = {
        '3ed0bd4a1957e0cc': patch_3ed0,
        '652db2d6618650db': patch_652d,
    }

    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        for h, fn in dxr_patchers.items():
            off, sz = CACHE_SHADERS[h]
            raw = cache_bytes[off:off + sz]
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
            off, sz = CACHE_SHADERS[h]
            raw = cache_bytes[off:off + sz]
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
