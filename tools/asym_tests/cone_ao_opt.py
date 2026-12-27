"""Lossless optimized Engine-Stereo DrawConeAO cone trace twins (Low 5x3, Medium 10x6, High 15x10).

Builds directly from the original 2.51 DrawConeAO cone-trace DXIL containers:
  bd244a4f6c553a6d  Low    ( 5 cones x  3 samples)
  518f4a6989d69d48  Medium (10 cones x  6 samples)
  3f10801f9e10a7be  High   (15 cones x 10 samples)

Optimizations over vanilla + stacked asym_ao_es / foveated_ao_shader:
  1. Clean/Fov split: clean `asym_ao_es` has compile-time constant trip count (5/10/15),
     constant dphi (2*pi/N), and zero cb3[15] gaze/foveation ALU; foveated `asym_ao_es_fov`
     layers cb3[15] cone reduction (mode 2/3) AFTER early-outs and is bound only when
     `xr_foveated_ao >= 2`.
  2. Early-outs in cheapest-first order right at shader entry:
       - Out-of-bounds dispatch guard (`tid.x >= W || tid.y >= H -> ret`).
       - (Optional HAM2 hook via ham_es_shaders.py right after eye NDC, before any texture load.)
       - Unconditional sky skip (`(t1 & 31) == 17`) before ANY t0 depth load, normal, TBN, or loop.
       - Unconditional no-AO skip (`(t1 & 31) == 16`, Pass 1 merged {16, 30, 31}) right after
         center pixel depth + view direction V (skips 4 neighbor depth loads, normal, TBN, jitter, loop).
  3. Prologue cleanup:
       - Eliminates all 3 expensive float `frem(2*x, W)` calls using exact integer modulo.
  4. Analytic tangent-plane horizon identity:
       - Because the cone basis (T, U) is orthonormal and orthogonal to V = normalize(P), the
         vanilla ray-plane intersection (`t_pl = dot(N,P)/dot(N,E)` + 3D point + `sqrt` + `fdiv`)
         simplifies identically to `s = cos_a * nt + sin_a * nb`, `h_plane = s * rsqrt(s*s + 1)`
         using 2 pixel-constant scalars `(nt, nb) = (-dot(N,T), -dot(N,U)) / dot(N,V)`.
       - Removes Nx, Ny, Nz, dot_N_P (4 VGPRs) and 10-15 `fdiv`s/px from the cone loop!
  5. Low-VGPR pixel-level interior/border split + 2-ahead pipelined gathers:
       - A conservative per-pixel margin test routes ~85-90% of pixels to `int_loop`, which has
         ZERO cross-eye registers (`kh, sep, cbx_bias, offa2, offb, stereo_on`), ZERO per-cone
         bounds branches, ZERO `Frc(2u)`, and 2-ahead software-pipelined `textureGather`s
         (keeping peak live VGPRs low for high Blackwell SM occupancy instead of spilling 6x4 gathers).
       - Border/seam pixels (~10-15%) run `brd_loop` with exact per-cone fast/edge stereo continuation
         (`STEREO_MAGIC` / `cross_steps`) and offscreen clamping.
       - Every sample uses `inv = rsqrt(max(d^2, 1e-20))`, `cos = num * inv`, `dist = d^2 * inv`
         (eliminating all 20 / 70 / 165 per-sample `sqrt + fdiv` pairs).

Usage:
  py -3.13 -B tools/asym_tests/cone_ao_opt.py --shaders build/patchday/shaders-2.51/extracted/static \
      --out-es src/Shaders/asym_ao_es --out-fov src/Shaders/asym_ao_es_fov
"""
import argparse
import math
import re
import struct
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / 'hidden_area_tests'))
import ham_shaders as ham  # noqa: E402
import dxil_container as dc  # noqa: E402

CONES_251 = {
    0xbd244a4f6c553a6d: (5, 3, 'DrawConeAO cone trace (Low 5x3)'),
    0x518f4a6989d69d48: (10, 6, 'DrawConeAO cone trace (Medium 10x6)'),
    0x3f10801f9e10a7be: (15, 10, 'DrawConeAO cone trace (High 15x10)'),
}

FOV_SCHEDULES = {
    15: ((7, 4), (5, 3)),
    10: ((5, 3), (4, 2)),
    5:  ((3, 2), (2, 2)),
}

MAGIC = 0x41734331
STEREO_MAGIC = 0x41735331
FAO_TAG_HI24 = 0x46414F00  # "FAO\0"
UNIT = 1.0 / 16384.0


def flt(v: float) -> str:
    v32, = struct.unpack('<f', struct.pack('<f', float(v)))
    if v32 == 0.0:
        return '-0.000000e+00' if math.copysign(1.0, v32) < 0 else '0.000000e+00'
    if v32 in (0.5, 1.0, 2.0, -1.0, 5.0, -5.0, 15.0, -15.0, 40.0, 50.0, -50.0, 1.5, 0.0625, 0.03125):
        return f'{v32:.6e}'
    return '0x%016X' % struct.unpack('>Q', struct.pack('>d', v32))[0]


def s32(v: int) -> int:
    return v if v < 0x80000000 else v - 0x100000000


def verify_original(ir: str, expected_cones: int, expected_samples: int) -> dict:
    m_cmp = re.search(r'(?m)^  %\d+ = icmp eq i32 %\d+, (5|10|15)\n', ir)
    if not m_cmp or int(m_cmp.group(1)) != expected_cones:
        raise ValueError(f'Expected {expected_cones} cones, found {m_cmp.group(1) if m_cmp else None}')
    gathers = re.findall(r'call .*@dx\.op\.textureGather\.f32\(', ir)
    if len(gathers) != expected_samples:
        raise ValueError(f'Expected {expected_samples} textureGather calls, found {len(gathers)}')
    m_dphi = re.search(r'(?m)^  %\d+ = fmul fast float %\d+, (0x[0-9A-Fa-f]+)\n  %\d+ = fadd fast float %\d+, %\d+\n  %\d+ = call float @dx\.op\.unary\.f32\(i32 13,', ir)
    m_invk = re.search(r'(?m)^  %250 = fmul fast float %248, (0x[0-9A-Fa-f]+)\n  br label %251\n', ir)
    if not m_dphi or not m_invk:
        raise ValueError('Could not extract dphi / invK literals from original IR')
    if 'i32 0, i32 3, i32 1, i32 236, null' not in ir:
        raise ValueError('Unexpected cb3 metadata size (expected 236)')
    if '!{i32 16, i32 16, i32 1}' not in ir:
        raise ValueError('Unexpected NumThreads (expected 16,16,1)')
    return {
        'dphi_lit': m_dphi.group(1),
        'invk_lit': m_invk.group(1),
    }


def emit_pipelined_fast_samples(add, pfx: str, samples: int, eps_d2: str) -> str:
    """Emit K in-bounds samples using 2-ahead software-pipelined textureGathers:
    keeps at most 2 textureGather responses live (low VGPR pressure -> high occupancy)
    while overlapping texture latency across consecutive samples with zero branches."""
    def emit_gather(k: int):
        if k == 0:
            uk, vk = f'%{pfx}u0', f'%{pfx}v0'
        else:
            kf = flt(float(k))
            uk, vk = f'%{pfx}u_{k}', f'%{pfx}v_{k}'
            add(f'  {uk} = call float @dx.op.tertiary.f32(i32 46, float %{pfx}du, float {kf}, float %{pfx}u0)')
            add(f'  {vk} = call float @dx.op.tertiary.f32(i32 46, float %{pfx}dv, float {kf}, float %{pfx}v0)')
        add(f'  %{pfx}g_{k} = call %dx.types.ResRet.f32 @dx.op.textureGather.f32(i32 73, %dx.types.Handle %3, %dx.types.Handle %4, float {uk}, float {vk}, float undef, float undef, i32 0, i32 0, i32 0)')

    def emit_eval(k: int, h_in: str) -> str:
        add(f'  %{pfx}g0_{k} = extractvalue %dx.types.ResRet.f32 %{pfx}g_{k}, 0')
        add(f'  %{pfx}g1_{k} = extractvalue %dx.types.ResRet.f32 %{pfx}g_{k}, 1')
        add(f'  %{pfx}g2_{k} = extractvalue %dx.types.ResRet.f32 %{pfx}g_{k}, 2')
        add(f'  %{pfx}g3_{k} = extractvalue %dx.types.ResRet.f32 %{pfx}g_{k}, 3')
        add(f'  %{pfx}m0_{k} = call float @dx.op.binary.f32(i32 35, float %{pfx}g2_{k}, float %{pfx}g3_{k})')
        add(f'  %{pfx}m1_{k} = call float @dx.op.binary.f32(i32 35, float %{pfx}g1_{k}, float %{pfx}m0_{k})')
        add(f'  %{pfx}z_{k} = call float @dx.op.binary.f32(i32 35, float %{pfx}g0_{k}, float %{pfx}m1_{k})')
        if k == 0:
            xdk, ydk, rdk = f'%{pfx}xd0', f'%{pfx}yd0', f'%{pfx}rd0'
        else:
            kf = flt(float(k))
            xdk, ydk, rdk = f'%{pfx}xd_{k}', f'%{pfx}yd_{k}', f'%{pfx}rd_{k}'
            add(f'  {xdk} = call float @dx.op.tertiary.f32(i32 46, float %{pfx}dxd, float {kf}, float %{pfx}xd0)')
            add(f'  {ydk} = call float @dx.op.tertiary.f32(i32 46, float %{pfx}dyd, float {kf}, float %{pfx}yd0)')
            add(f'  {rdk} = call float @dx.op.tertiary.f32(i32 46, float %{pfx}drd, float {kf}, float %{pfx}rd0)')
        zk = f'%{pfx}z_{k}'
        add(f'  %{pfx}sx_{k} = fmul fast float {zk}, {xdk}')
        add(f'  %{pfx}sy_{k} = fmul fast float {zk}, {ydk}')
        add(f'  %{pfx}num_{k} = call float @dx.op.tertiary.f32(i32 46, float {zk}, float {rdk}, float %neg_dot_V_P)')
        add(f'  %{pfx}dx_{k} = fsub fast float %Px, %{pfx}sx_{k}')
        add(f'  %{pfx}dy_{k} = fadd fast float %{pfx}sy_{k}, %Py_up')
        add(f'  %{pfx}dz_{k} = fsub fast float {zk}, %zc')
        add(f'  %{pfx}d2_{k} = call float @dx.op.dot3.f32(i32 55, float %{pfx}dx_{k}, float %{pfx}dy_{k}, float %{pfx}dz_{k}, float %{pfx}dx_{k}, float %{pfx}dy_{k}, float %{pfx}dz_{k})')
        add(f'  %{pfx}d2s_{k} = call float @dx.op.binary.f32(i32 35, float %{pfx}d2_{k}, float {eps_d2})')
        add(f'  %{pfx}inv_{k} = call float @dx.op.unary.f32(i32 25, float %{pfx}d2s_{k})')
        add(f'  %{pfx}cos_{k} = fmul fast float %{pfx}num_{k}, %{pfx}inv_{k}')
        add(f'  %{pfx}dist_{k} = fmul fast float %{pfx}d2_{k}, %{pfx}inv_{k}')
        add(f'  %{pfx}f0_{k} = fsub fast float %{pfx}dist_{k}, %max_d')
        add(f'  %{pfx}fade_{k} = call float @dx.op.unary.f32(i32 7, float %{pfx}f0_{k})')
        add(f'  %{pfx}diff_{k} = fsub fast float %{pfx}hpl, %{pfx}cos_{k}')
        add(f'  %{pfx}val_{k} = call float @dx.op.tertiary.f32(i32 46, float %{pfx}diff_{k}, float %{pfx}fade_{k}, float %{pfx}cos_{k})')
        add(f'  %{pfx}h_{k} = call float @dx.op.binary.f32(i32 36, float {h_in}, float %{pfx}val_{k})')
        return f'%{pfx}h_{k}'

    # Prime 2 gathers in flight, then alternate issue(k+2) / eval(k)
    prefetch = min(2, samples)
    for k in range(prefetch):
        emit_gather(k)
    h_cur = '1.000000e+00'
    for k in range(samples):
        if k + prefetch < samples:
            emit_gather(k + prefetch)
        h_cur = emit_eval(k, h_cur)
    return h_cur


def emit_cone_accum(add, pfx: str, h_min: str, cos_a: str, sin_a: str,
                    ao_acc: str, bnx_acc: str, bny_acc: str, bnz_acc: str,
                    ci: str, ci_f: str, dphi_use: str, trip_use: str,
                    exit_lbl: str, hdr_lbl: str):
    """Verbatim bent-normal & AO accumulation polynomial per cone."""
    add(f'  %{pfx}ao_t0 = fadd fast float {h_min}, 1.000000e+00')
    add(f'  %{pfx}ao_next = call float @dx.op.tertiary.f32(i32 46, float %{pfx}ao_t0, float {dphi_use}, float {ao_acc})')
    add(f'  %{pfx}p1 = call float @dx.op.tertiary.f32(i32 46, float {h_min}, float 0x3FA2561F80000000, float 0x3FDF9E98A0000000)')
    add(f'  %{pfx}bn_z0 = call float @dx.op.tertiary.f32(i32 46, float %{pfx}p1, float {h_min}, float 0xBFE13431A0000000)')
    add(f'  %{pfx}bn_z0sq = fmul fast float %{pfx}bn_z0, %{pfx}bn_z0')
    add(f'  %{pfx}bn_r2 = fsub fast float 1.000000e+00, %{pfx}bn_z0sq')
    add(f'  %{pfx}bn_r = call float @dx.op.unary.f32(i32 24, float %{pfx}bn_r2)')
    add(f'  %{pfx}w0 = call float @dx.op.tertiary.f32(i32 46, float {h_min}, float 0x3FEB2EA700000000, float 0x3FEDC6C580000000)')
    add(f'  %{pfx}h2 = fmul float {h_min}, {h_min}')
    add(f'  %{pfx}w1 = fmul fast float %{pfx}h2, 0x3FBAB04D60000000')
    add(f'  %{pfx}w2 = fsub fast float %{pfx}w0, %{pfx}w1')
    add(f'  %{pfx}w3a = fmul fast float %{pfx}h2, 0x3FAE49CF80000000')
    add(f'  %{pfx}w3 = fmul fast float %{pfx}w3a, {h_min}')
    add(f'  %{pfx}w4 = fsub fast float %{pfx}w2, %{pfx}w3')
    add(f'  %{pfx}h4 = fmul float %{pfx}h2, %{pfx}h2')
    add(f'  %{pfx}w5 = fmul fast float %{pfx}h4, 0x3FA3A274E0000000')
    add(f'  %{pfx}bn_w = fsub fast float %{pfx}w4, %{pfx}w5')
    add(f'  %{pfx}bn_rw = fmul fast float %{pfx}bn_r, %{pfx}bn_w')
    add(f'  %{pfx}bnx_next = call float @dx.op.tertiary.f32(i32 46, float %{pfx}bn_rw, float {cos_a}, float {bnx_acc})')
    add(f'  %{pfx}bny_d = fmul fast float %{pfx}bn_rw, {sin_a}')
    add(f'  %{pfx}bny_next = fsub fast float {bny_acc}, %{pfx}bny_d')
    add(f'  %{pfx}bnz_d = fmul fast float %{pfx}bn_z0, %{pfx}bn_w')
    add(f'  %{pfx}bnz_next = fsub fast float {bnz_acc}, %{pfx}bnz_d')
    add(f'  %{pfx}ci_next = add nuw nsw i32 {ci}, 1')
    add(f'  %{pfx}ci_f_next = fadd fast float {ci_f}, 1.000000e+00')
    add(f'  %{pfx}cone_done = icmp eq i32 %{pfx}ci_next, {trip_use}')
    add(f'  br i1 %{pfx}cone_done, label %{exit_lbl}, label %{hdr_lbl}')


def emit_optimized_ir(orig_ir: str, cones: int, samples: int, foveated: bool) -> str:
    info = verify_original(orig_ir, cones, samples)
    dphi_lit = info['dphi_lit']
    invk_lit = info['invk_lit']
    cb3_size = 256 if foveated else 236
    cb3_type = (
        '%hostlayout.CustomConstantBuffer = type { <4 x float>, <4 x float>, <4 x float>, float, i32, <2 x i32>, '
        '[4 x <4 x float>], [4 x <4 x float>], <4 x float>, <4 x float>, float, i32, i32, <4 x i32> }'
        if foveated else
        '%hostlayout.CustomConstantBuffer = type { <4 x float>, <4 x float>, <4 x float>, float, i32, <2 x i32>, '
        '[4 x <4 x float>], [4 x <4 x float>], <4 x float>, <4 x float>, float, i32, i32 }'
    )

    lines = []
    add = lines.append

    add('target datalayout = "e-m:e-p:32:32-i1:32-i8:32-i16:32-i32:32-i64:64-f16:32-f32:32-f64:64-n8:16:32:64"')
    add('target triple = "dxil-ms-dx"')
    add('')
    add('%dx.types.Handle = type { i8* }')
    add('%dx.types.CBufRet.f32 = type { float, float, float, float }')
    add('%dx.types.ResRet.f32 = type { float, float, float, float, i32 }')
    add('%dx.types.CBufRet.i32 = type { i32, i32, i32, i32 }')
    add('%dx.types.ResRet.i32 = type { i32, i32, i32, i32, i32 }')
    add('%"class.Texture2D<float>" = type { float, %"class.Texture2D<float>::mips_type" }')
    add('%"class.Texture2D<float>::mips_type" = type { i32 }')
    add('%"class.Texture2D<unsigned int>" = type { i32, %"class.Texture2D<unsigned int>::mips_type" }')
    add('%"class.Texture2D<unsigned int>::mips_type" = type { i32 }')
    add('%"class.RWTexture2D<vector<float, 4> >" = type { <4 x float> }')
    add(cb3_type)
    add('%struct.SamplerState = type { i32 }')
    add('')
    add('define void @cs_main_() {')

    add('  %1 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 1, i32 0, i32 0, i1 false)  ; u0')
    add('  %2 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 1, i32 1, i1 false)  ; t1 mat')
    add('  %3 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 0, i32 0, i1 false)  ; t0 depth')
    add('  %4 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 3, i32 0, i32 0, i1 false)  ; s0')
    add('  %5 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 2, i32 0, i32 3, i1 false)  ; cb3')

    add('  %tx = call i32 @dx.op.threadId.i32(i32 93, i32 0)')
    add('  %ty = call i32 @dx.op.threadId.i32(i32 93, i32 1)')
    add('  %cb1 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 1)')
    add('  %invW = extractvalue %dx.types.CBufRet.f32 %cb1, 0')
    add('  %invH = extractvalue %dx.types.CBufRet.f32 %cb1, 1')
    add('  %W = extractvalue %dx.types.CBufRet.f32 %cb1, 2')
    add('  %H = extractvalue %dx.types.CBufRet.f32 %cb1, 3')
    add('  %Wi = fptoui float %W to i32')
    add('  %Hi = fptoui float %H to i32')
    add('  %inX = icmp ult i32 %tx, %Wi')
    add('  %inY = icmp ult i32 %ty, %Hi')
    add('  %inBounds = and i1 %inX, %inY')
    add('  br i1 %inBounds, label %inb, label %early_ret')
    add('')
    add('early_ret:')
    add('  ret void')
    add('')
    add('inb:')
    add('  %cb14i = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle %5, i32 14)')
    add('  %halves_i = extractvalue %dx.types.CBufRet.i32 %cb14i, 1')
    add('  %shift_raw = extractvalue %dx.types.CBufRet.i32 %cb14i, 2')
    add('  %asym.ao.hon = icmp ne i32 %halves_i, 0')
    add('  %halfW = fmul fast float %W, 5.000000e-01')
    add('  %txf = uitofp i32 %tx to float')
    add('  %tyf = uitofp i32 %ty to float')
    add('  %tidc = fadd fast float %txf, 5.000000e-01')
    add('  %asym.ao.left = fcmp fast olt float %tidc, %halfW')
    add('  %left_orig = fcmp fast olt float %txf, %halfW')
    add('  %tx2 = shl i32 %tx, 1')
    add('  %tx2_ge = icmp uge i32 %tx2, %Wi')
    add('  %tx2_sub = sub i32 %tx2, %Wi')
    add('  %tx_mod = select i1 %tx2_ge, i32 %tx2_sub, i32 %tx2')
    add('  %x_fold = select i1 %asym.ao.hon, i32 %tx_mod, i32 %tx')
    add('  %shift_m = and i32 %shift_raw, 31')
    add('  %shift_z = icmp eq i32 %shift_m, 0')
    add('  %pix_off = select i1 %shift_z, float 0.000000e+00, float 5.000000e-01')
    add('  %xfold_f = uitofp i32 %x_fold to float')
    add('  %x_off = fadd fast float %pix_off, %xfold_f')
    add('  %y_off = fadd fast float %pix_off, %tyf')
    add('  %cb2 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 2)')
    add('  %subInvW = extractvalue %dx.types.CBufRet.f32 %cb2, 0')
    add('  %subInvH = extractvalue %dx.types.CBufRet.f32 %cb2, 1')
    add('  %subW = extractvalue %dx.types.CBufRet.f32 %cb2, 2')
    add('  %subH = extractvalue %dx.types.CBufRet.f32 %cb2, 3')
    add('  %two_subInvW = fmul fast float %subInvW, 2.000000e+00')
    add('  %two_subInvH = fmul fast float %subInvH, 2.000000e+00')
    add('  %ndc_x0 = fmul fast float %two_subInvW, %x_off')
    add('  %ndc_y0 = fmul fast float %two_subInvH, %y_off')
    # First two `-1.0` adds in shader: eye NDC (y down) -- early anchor for ham_es_shaders.py::cone_ao!
    add('  %ndc_x = fadd fast float %ndc_x0, -1.000000e+00')
    add('  %ndc_y = fadd fast float %ndc_y0, -1.000000e+00')

    # --- Unconditional SKY early-out (mat_id == 17) BEFORE any t0 load or asym_ao/fov prelude! ---
    add('  %t1_r = call %dx.types.ResRet.i32 @dx.op.textureLoad.i32(i32 66, %dx.types.Handle %2, i32 0, i32 %tx, i32 %ty, i32 undef, i32 undef, i32 undef, i32 undef)')
    add('  %t1_v = extractvalue %dx.types.ResRet.i32 %t1_r, 0')
    add('  %mat_id = and i32 %t1_v, 31')
    add('  %is_sky = icmp eq i32 %mat_id, 17')
    add('  br i1 %is_sky, label %sky_exit, label %non_sky')
    add('')
    add('sky_exit:')
    add('  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %1, i32 %tx, i32 %ty, i32 undef, float 5.000000e-01, float 5.000000e-01, float 1.000000e+00, float 1.000000e+00, i8 15)')
    add('  ret void')
    add('')
    add('non_sky:')
    add('  %t0_c = call %dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32 66, %dx.types.Handle %3, i32 0, i32 %tx, i32 %ty, i32 undef, i32 undef, i32 undef, i32 undef)')
    add('  %zc = extractvalue %dx.types.ResRet.f32 %t0_c, 0')
    add('  %cb0 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 0)')
    add('  %tanX = extractvalue %dx.types.CBufRet.f32 %cb0, 0')
    add('  %tanY = extractvalue %dx.types.CBufRet.f32 %cb0, 1')
    add('  %cb12 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 12)')
    add('  %l_tanX = extractvalue %dx.types.CBufRet.f32 %cb12, 0')
    add('  %l_tanY = extractvalue %dx.types.CBufRet.f32 %cb12, 1')
    add('  %zf = extractvalue %dx.types.CBufRet.f32 %cb12, 2')
    add('  %wf = extractvalue %dx.types.CBufRet.f32 %cb12, 3')
    add('  %z_bits = bitcast float %zf to i32')
    add('  %w_bits = bitcast float %wf to i32')
    add('  %cb13 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 13)')
    add('  %r_tanX = extractvalue %dx.types.CBufRet.f32 %cb13, 0')
    add('  %r_tanY = extractvalue %dx.types.CBufRet.f32 %cb13, 1')
    add('  %rf = extractvalue %dx.types.CBufRet.f32 %cb13, 3')
    add('  %r_bits = bitcast float %rf to i32')
    add(f'  %ok_mono = icmp eq i32 %w_bits, {s32(MAGIC)}')
    add(f'  %ok_st = icmp eq i32 %w_bits, {s32(STEREO_MAGIC)}')
    add('  %stereo_on = and i1 %ok_st, %asym.ao.hon')
    unit_lit = flt(UNIT)
    add('  %Lxs = shl i32 %z_bits, 16')
    add('  %Lxi = ashr i32 %Lxs, 16')
    add('  %Lyi = ashr i32 %z_bits, 16')
    add('  %Lxf = sitofp i32 %Lxi to float')
    add('  %Lyf = sitofp i32 %Lyi to float')
    add(f'  %Lx = fmul fast float %Lxf, {unit_lit}')
    add(f'  %Ly = fmul fast float %Lyf, {unit_lit}')
    add('  %Rxs = shl i32 %r_bits, 16')
    add('  %Rxi = ashr i32 %Rxs, 16')
    add('  %Ryi = ashr i32 %r_bits, 16')
    add('  %Rxf = sitofp i32 %Rxi to float')
    add('  %Ryf = sitofp i32 %Ryi to float')
    add(f'  %Rx = fmul fast float %Rxf, {unit_lit}')
    add(f'  %Ry = fmul fast float %Ryf, {unit_lit}')
    add('  %mx = select i1 %ok_mono, float %Lx, float 0.000000e+00')
    add('  %my = select i1 %ok_mono, float %Ly, float 0.000000e+00')
    add('  %ax = select i1 %asym.ao.left, float %Lx, float %Rx')
    add('  %ay = select i1 %asym.ao.left, float %Ly, float %Ry')
    add('  %cbx = select i1 %asym.ao.left, float %Rx, float %Lx')
    add('  %cx = select i1 %ok_st, float %ax, float %mx')
    add('  %cy = select i1 %ok_st, float %ay, float %my')

    # Pixel UV and 3D view position P = (%Px, %Py_up, -%zc)
    add('  %x_pix_f = fadd fast float %pix_off, %txf')
    add('  %u_pix = fmul fast float %x_pix_f, %invW')
    add('  %v_pix = fmul fast float %y_off, %invH')
    add('  %u_pix2 = fmul fast float %u_pix, 2.000000e+00')
    add('  %u_pix_frc = call float @dx.op.unary.f32(i32 22, float %u_pix2)')
    add('  %u_loc_pix = select i1 %asym.ao.hon, float %u_pix_frc, float %u_pix')
    add('  %w_scale = fmul fast float %W, %subInvW')
    add('  %h_scale = fmul fast float %H, %subInvH')
    add('  %two_w_scale = fmul fast float %w_scale, 2.000000e+00')
    add('  %two_h_scale = fmul fast float %h_scale, 2.000000e+00')
    add('  %p_ndc_x0 = fmul fast float %u_loc_pix, %two_w_scale')
    add('  %p_ndc_y0 = fmul fast float %v_pix, %two_h_scale')
    add('  %p_ndc_x1 = fadd fast float %p_ndc_x0, -1.000000e+00')
    add('  %p_ndc_y1 = fadd fast float %p_ndc_y0, -1.000000e+00')
    add('  %p_ndc_x = fsub fast float %p_ndc_x1, %cx')
    add('  %p_ndc_y = fsub fast float %p_ndc_y1, %cy')
    add('  %tanX_zc = fmul fast float %tanX, %zc')
    add('  %tanY_zc = fmul fast float %tanY, %zc')
    add('  %Px = fmul fast float %tanX_zc, %p_ndc_x')
    add('  %Py_dn = fmul fast float %tanY_zc, %p_ndc_y')
    add('  %Py_up = fsub fast float -0.000000e+00, %Py_dn')
    add('  %Pz_neg = fsub fast float -0.000000e+00, %zc')
    add('  %P_len2 = call float @dx.op.dot3.f32(i32 55, float %Px, float %Py_up, float %Pz_neg, float %Px, float %Py_up, float %Pz_neg)')
    add('  %P_invlen = call float @dx.op.unary.f32(i32 25, float %P_len2)')
    add('  %Vx = fmul fast float %Px, %P_invlen')
    add('  %Vy = fmul fast float %Py_up, %P_invlen')
    add('  %Vz = fmul fast float %Pz_neg, %P_invlen')

    # --- Unconditional NO-AO early-out (mat_id == 16: Pass 1 merged {16, 30, 31}) ---
    add('  %is_noao = icmp eq i32 %mat_id, 16')
    add('  br i1 %is_noao, label %noao_exit, label %do_ao')
    add('')
    add('noao_exit:')
    add('  %na_x = call float @dx.op.tertiary.f32(i32 46, float %Vx, float -5.000000e-01, float 5.000000e-01)')
    add('  %na_y = call float @dx.op.tertiary.f32(i32 46, float %Vy, float 5.000000e-01, float 5.000000e-01)')
    add('  %na_z = call float @dx.op.tertiary.f32(i32 46, float %Vz, float -5.000000e-01, float 5.000000e-01)')
    add('  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %1, i32 %tx, i32 %ty, i32 undef, float %na_x, float %na_y, float %na_z, float 1.000000e+00, i8 15)')
    add('  ret void')
    add('')
    add('do_ao:')
    # 4 neighbor depth loads -> surface normal N = (Nx, Ny, Nz)
    add('  %c_ndc_x = fsub fast float %ndc_x, %cx')
    add('  %c_ndc_y = fsub fast float %ndc_y, %cy')
    add('  %cx_pos = fmul fast float %tanX_zc, %c_ndc_x')
    add('  %cy_pos = fmul fast float %tanY_zc, %c_ndc_y')
    add('  %xm1 = add i32 %tx, -1')
    add('  %xp1 = add i32 %tx, 1')
    add('  %ym1 = add i32 %ty, -1')
    add('  %yp1 = add i32 %ty, 1')
    add('  %t0_l = call %dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32 66, %dx.types.Handle %3, i32 0, i32 %xm1, i32 %ty, i32 undef, i32 undef, i32 undef, i32 undef)')
    add('  %zl = extractvalue %dx.types.ResRet.f32 %t0_l, 0')
    add('  %t0_r = call %dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32 66, %dx.types.Handle %3, i32 0, i32 %xp1, i32 %ty, i32 undef, i32 undef, i32 undef, i32 undef)')
    add('  %zr = extractvalue %dx.types.ResRet.f32 %t0_r, 0')
    add('  %t0_u = call %dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32 66, %dx.types.Handle %3, i32 0, i32 %tx, i32 %ym1, i32 undef, i32 undef, i32 undef, i32 undef)')
    add('  %zu = extractvalue %dx.types.ResRet.f32 %t0_u, 0')
    add('  %t0_d = call %dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32 66, %dx.types.Handle %3, i32 0, i32 %tx, i32 %yp1, i32 undef, i32 undef, i32 undef, i32 undef)')
    add('  %zd = extractvalue %dx.types.ResRet.f32 %t0_d, 0')

    add('  %dl0 = fsub fast float %zl, %zc')
    add('  %dl = call float @dx.op.unary.f32(i32 6, float %dl0)')
    add('  %dr0 = fsub fast float %zr, %zc')
    add('  %dr = call float @dx.op.unary.f32(i32 6, float %dr0)')
    add('  %pick_l = fcmp fast olt float %dl, %dr')
    add('  %dx_i = select i1 %pick_l, i32 -1, i32 1')
    add('  %z_nbx = select i1 %pick_l, float %zl, float %zr')
    add('  %du0 = fsub fast float %zu, %zc')
    add('  %du_a = call float @dx.op.unary.f32(i32 6, float %du0)')
    add('  %dd0 = fsub fast float %zd, %zc')
    add('  %dd_a = call float @dx.op.unary.f32(i32 6, float %dd0)')
    add('  %pick_u = fcmp fast olt float %du_a, %dd_a')
    add('  %dy_i = select i1 %pick_u, i32 -1, i32 1')
    add('  %z_nby = select i1 %pick_u, float %zu, float %zd')

    add('  %x_nb_raw = add i32 %dx_i, %tx')
    add('  %x_nb2 = shl i32 %x_nb_raw, 1')
    add('  %xnb_ge1 = icmp uge i32 %x_nb2, %Wi')
    add('  %xnb_sub1 = sub i32 %x_nb2, %Wi')
    add('  %xnb_m1 = select i1 %xnb_ge1, i32 %xnb_sub1, i32 %x_nb2')
    add('  %xnb_ge2 = icmp uge i32 %xnb_m1, %Wi')
    add('  %xnb_sub2 = sub i32 %xnb_m1, %Wi')
    add('  %xnb_mod = select i1 %xnb_ge2, i32 %xnb_sub2, i32 %xnb_m1')
    add('  %x_nb_fold = select i1 %asym.ao.hon, i32 %xnb_mod, i32 %x_nb_raw')
    add('  %x_nb_f = uitofp i32 %x_nb_fold to float')
    add('  %x_nb_off = fadd fast float %pix_off, %x_nb_f')
    add('  %x_nb_ndc0 = fmul fast float %two_subInvW, %x_nb_off')
    add('  %x_nb_ndc1 = fadd fast float %x_nb_ndc0, -1.000000e+00')
    add('  %x_nb_ndc = fsub fast float %x_nb_ndc1, %cx')
    add('  %tanX_znbx = fmul fast float %tanX, %z_nbx')
    add('  %nbx_x = fmul fast float %tanX_znbx, %x_nb_ndc')

    add('  %y_nb = add i32 %dy_i, %ty')
    add('  %y_nb_f = uitofp i32 %y_nb to float')
    add('  %y_nb_off = fadd fast float %pix_off, %y_nb_f')
    add('  %y_nb_ndc0 = fmul fast float %two_subInvH, %y_nb_off')
    add('  %y_nb_ndc1 = fadd fast float %y_nb_ndc0, -1.000000e+00')
    add('  %y_nb_ndc = fsub fast float %y_nb_ndc1, %cy')
    add('  %tanX_znby = fmul fast float %tanX, %z_nby')
    add('  %nby_x = fmul fast float %tanX_znby, %c_ndc_x')
    add('  %tanY_znby = fmul fast float %tanY, %z_nby')
    add('  %nby_y = fmul fast float %tanY_znby, %y_nb_ndc')

    add('  %e2x = fsub fast float %nby_x, %cx_pos')
    add('  %e2y = fsub fast float %cy_pos, %nby_y')
    add('  %e2z = fsub fast float %zc, %z_nby')
    add('  %e1x = fsub fast float %nbx_x, %cx_pos')
    add('  %dz1 = fsub fast float %zc, %z_nbx')
    add('  %e1y0 = fmul fast float %tanY, %dz1')
    add('  %e1y = fmul fast float %c_ndc_y, %e1y0')
    add('  %crx0 = fmul fast float %e1y, %e2z')
    add('  %crx1 = fmul fast float %e2y, %dz1')
    add('  %crx = fsub fast float %crx0, %crx1')
    add('  %cry0 = fmul fast float %e2x, %dz1')
    add('  %cry1 = fmul fast float %e1x, %e2z')
    add('  %cry = fsub fast float %cry0, %cry1')
    add('  %crz0 = fmul fast float %e2y, %e1x')
    add('  %crz1 = fmul fast float %e2x, %e1y')
    add('  %crz = fsub fast float %crz0, %crz1')
    add('  %n_len2 = call float @dx.op.dot3.f32(i32 55, float %crx, float %cry, float %crz, float %crx, float %cry, float %crz)')
    add('  %n_invlen = call float @dx.op.unary.f32(i32 25, float %n_len2)')
    add('  %neg_dxi = sub nsw i32 0, %dx_i')
    add('  %nsign_i = mul nsw i32 %dy_i, %neg_dxi')
    add('  %nsign = sitofp i32 %nsign_i to float')
    add('  %n_scale = fmul fast float %n_invlen, %nsign')
    add('  %Nx = fmul fast float %n_scale, %crx')
    add('  %Ny = fmul fast float %n_scale, %cry')
    add('  %Nz = fmul fast float %n_scale, %crz')

    # Orthonormal basis around V: T = (Tx, 0, Tz), U = (-Bx, By, Bz)
    add('  %neg_Vx = fsub fast float -0.000000e+00, %Vx')
    add('  %T_len2 = call float @dx.op.dot3.f32(i32 55, float %Vz, float 0.000000e+00, float %neg_Vx, float %Vz, float 0.000000e+00, float %neg_Vx)')
    add('  %T_invlen = call float @dx.op.unary.f32(i32 25, float %T_len2)')
    add('  %Tx = fmul fast float %T_invlen, %Vz')
    add('  %Tz = fmul fast float %T_invlen, %neg_Vx')
    add('  %Bx = fmul fast float %Tz, %Vy')
    add('  %By0 = fmul fast float %Tz, %Vx')
    add('  %By1 = fmul fast float %Tx, %Vz')
    add('  %By = fsub fast float %By0, %By1')
    add('  %Bz = fmul fast float %Vy, %Tx')
    add('  %dot_V_P = call float @dx.op.dot3.f32(i32 55, float %Vx, float %Vy, float %Vz, float %Px, float %Py_up, float %Pz_neg)')
    add('  %neg_dot_V_P = fsub fast float -0.000000e+00, %dot_V_P')

    # Analytic horizon tangent-plane scalars: nt = -dot(N, T) / dot(N, V), nb = -dot(N, U) / dot(N, V)
    # Frees Nx, Ny, Nz, dot_N_P completely before the cone loop AND eliminates 10-15 fdivs/px!
    add('  %dot_N_V = call float @dx.op.dot3.f32(i32 55, float %Nx, float %Ny, float %Nz, float %Vx, float %Vy, float %Vz)')
    add('  %dot_N_T = call float @dx.op.dot3.f32(i32 55, float %Nx, float %Ny, float %Nz, float %Tx, float 0.000000e+00, float %Tz)')
    add('  %neg_Bx = fsub fast float -0.000000e+00, %Bx')
    add('  %dot_N_U = call float @dx.op.dot3.f32(i32 55, float %Nx, float %Ny, float %Nz, float %neg_Bx, float %By, float %Bz)')
    add('  %nv_abs = call float @dx.op.unary.f32(i32 6, float %dot_N_V)')
    add(f'  %nv_zero = fcmp fast olt float %nv_abs, {flt(1e-12)}')
    add('  %nv_safe = select i1 %nv_zero, float 1.000000e+00, float %dot_N_V')
    add('  %neg_inv_nv = fdiv fast float -1.000000e+00, %nv_safe')
    add('  %nt = fmul fast float %dot_N_T, %neg_inv_nv')
    add('  %nb = fmul fast float %dot_N_U, %neg_inv_nv')

    # Foveation decode (ONLY in asym_ao_es_fov; 0 instructions in clean asym_ao_es!)
    if foveated:
        (m2_mid, m2_out), (m3_mid, m3_out) = FOV_SCHEDULES[cones]
        inv_u16 = flt(1.0 / 65535.0)
        dp_m2_mid = flt(2.0 * math.pi / m2_mid)
        dp_m2_out = flt(2.0 * math.pi / m2_out)
        dp_m3_mid = flt(2.0 * math.pi / m3_mid)
        dp_m3_out = flt(2.0 * math.pi / m3_out)
        add('  %fov.r15 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle %5, i32 15)')
        add('  %fov.gL = extractvalue %dx.types.CBufRet.i32 %fov.r15, 0')
        add('  %fov.gR = extractvalue %dx.types.CBufRet.i32 %fov.r15, 1')
        add('  %fov.rad = extractvalue %dx.types.CBufRet.i32 %fov.r15, 2')
        add('  %fov.ctl = extractvalue %dx.types.CBufRet.i32 %fov.r15, 3')
        add('  %fov.tag = and i32 %fov.ctl, -256')
        add(f'  %fov.tag_ok = icmp eq i32 %fov.tag, {s32(FAO_TAG_HI24)}')
        add('  %fov.raw_mode = and i32 %fov.ctl, 255')
        add('  %fov.mode = select i1 %fov.tag_ok, i32 %fov.raw_mode, i32 0')
        add('  %fov.eye_w0 = select i1 %stereo_on, float %halfW, float %W')
        add('  %fov.eye_w = call float @dx.op.binary.f32(i32 35, float %fov.eye_w0, float 1.000000e+00)')
        add('  %fov.h_safe = call float @dx.op.binary.f32(i32 35, float %H, float 1.000000e+00)')
        add('  %fov.x_right = fsub fast float %tidc, %halfW')
        add('  %fov.is_right = xor i1 %asym.ao.left, true')
        add('  %fov.use_right = and i1 %stereo_on, %fov.is_right')
        add('  %fov.eye_x = select i1 %fov.use_right, float %fov.x_right, float %tidc')
        add('  %fov.u = fdiv fast float %fov.eye_x, %fov.eye_w')
        add('  %fov.yc = fadd fast float %tyf, 5.000000e-01')
        add('  %fov.v = fdiv fast float %fov.yc, %fov.h_safe')
        add('  %fov.gp = select i1 %fov.use_right, i32 %fov.gR, i32 %fov.gL')
        add('  %fov.gxi = and i32 %fov.gp, 65535')
        add('  %fov.gyi = lshr i32 %fov.gp, 16')
        add('  %fov.gxf = uitofp i32 %fov.gxi to float')
        add('  %fov.gyf = uitofp i32 %fov.gyi to float')
        add(f'  %fov.gu = fmul fast float %fov.gxf, {inv_u16}')
        add(f'  %fov.gv = fmul fast float %fov.gyf, {inv_u16}')
        add('  %fov.r0i = and i32 %fov.rad, 65535')
        add('  %fov.r1i = lshr i32 %fov.rad, 16')
        add('  %fov.r0f = uitofp i32 %fov.r0i to float')
        add('  %fov.r1f = uitofp i32 %fov.r1i to float')
        add(f'  %fov.rin = fmul fast float %fov.r0f, {inv_u16}')
        add(f'  %fov.rout = fmul fast float %fov.r1f, {inv_u16}')
        add('  %fov.rin2 = fmul fast float %fov.rin, %fov.rin')
        add('  %fov.rout2 = fmul fast float %fov.rout, %fov.rout')
        add('  %fov.du = fsub fast float %fov.u, %fov.gu')
        add('  %fov.dv = fsub fast float %fov.v, %fov.gv')
        add('  %fov.du2 = fmul fast float %fov.du, %fov.du')
        add('  %fov.dv2 = fmul fast float %fov.dv, %fov.dv')
        add('  %fov.d2 = fadd fast float %fov.du2, %fov.dv2')
        add('  %fov.mid = fcmp fast ogt float %fov.d2, %fov.rin2')
        add('  %fov.out = fcmp fast ogt float %fov.d2, %fov.rout2')
        add('  %fov.m2 = icmp eq i32 %fov.mode, 2')
        add('  %fov.m3 = icmp sge i32 %fov.mode, 3')
        add(f'  %fov.n2a = select i1 %fov.mid, i32 {m2_mid}, i32 {cones}')
        add(f'  %fov.n2 = select i1 %fov.out, i32 {m2_out}, i32 %fov.n2a')
        add(f'  %fov.dp2a = select i1 %fov.mid, float {dp_m2_mid}, float {dphi_lit}')
        add(f'  %fov.dp2 = select i1 %fov.out, float {dp_m2_out}, float %fov.dp2a')
        add(f'  %fov.n3a = select i1 %fov.mid, i32 {m3_mid}, i32 {cones}')
        add(f'  %fov.n3 = select i1 %fov.out, i32 {m3_out}, i32 %fov.n3a')
        add(f'  %fov.dp3a = select i1 %fov.mid, float {dp_m3_mid}, float {dphi_lit}')
        add(f'  %fov.dp3 = select i1 %fov.out, float {dp_m3_out}, float %fov.dp3a')
        add(f'  %fov.na = select i1 %fov.m2, i32 %fov.n2, i32 {cones}')
        add('  %fov.n = select i1 %fov.m3, i32 %fov.n3, i32 %fov.na')
        add(f'  %fov.dpa = select i1 %fov.m2, float %fov.dp2, float {dphi_lit}')
        add('  %fov.dphi = select i1 %fov.m3, float %fov.dp3, float %fov.dpa')
        dphi_use = '%fov.dphi'
        trip_use = '%fov.n'
    else:
        dphi_use = dphi_lit
        trip_use = str(cones)

    # Bayer 4x4 spatio-temporal jitter
    add('  %mat_hi = and i32 %t1_v, -32')
    add('  %no_jit = icmp eq i32 %mat_hi, 160')
    add('  br i1 %no_jit, label %jit_done, label %do_jit')
    add('')
    add('do_jit:')
    add('  %b_x0 = and i32 %tx, 1')
    add('  %b_y0 = and i32 %ty, 1')
    add('  %b_xy = xor i32 %b_y0, %b_x0')
    add('  %b_xy2 = shl nuw nsw i32 %b_xy, 1')
    add('  %b_hi1 = or i32 %b_xy2, %b_y0')
    add('  %b_hi1s = shl nuw nsw i32 %b_hi1, 2')
    add('  %b_y1 = lshr i32 %ty, 1')
    add('  %b_y1m = and i32 %b_y1, 1')
    add('  %b_y1s = shl nuw nsw i32 %b_y1m, 1')
    add('  %b_x1 = and i32 %tx, 2')
    add('  %b_lo1x = xor i32 %b_y1s, %b_x1')
    add('  %b_lo1 = or i32 %b_lo1x, %b_y1m')
    add('  %b_idx1 = or i32 %b_lo1, %b_hi1s')
    add('  %b_f1 = uitofp i32 %b_idx1 to float')
    add('  %b_s1 = call float @dx.op.tertiary.f32(i32 46, float %b_f1, float 6.250000e-02, float 3.125000e-02)')
    add('  %cb3 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 3)')
    add('  %t_jit = extractvalue %dx.types.CBufRet.f32 %cb3, 0')
    add('  %b_t1 = fadd fast float %b_s1, %t_jit')
    add('  %b_fr1 = call float @dx.op.unary.f32(i32 22, float %b_t1)')
    add(f'  %phi_jit = fmul fast float %b_fr1, {dphi_use}')
    add('  %b_hi2 = or i32 %b_xy2, %b_x0')
    add('  %b_hi2s = shl nuw nsw i32 %b_hi2, 2')
    add('  %b_x1r = lshr i32 %tx, 1')
    add('  %b_x1m = and i32 %b_x1r, 1')
    add('  %b_x1s = shl nuw nsw i32 %b_x1m, 1')
    add('  %b_y1b = and i32 %ty, 2')
    add('  %b_lo2x = xor i32 %b_x1s, %b_y1b')
    add('  %b_lo2 = or i32 %b_lo2x, %b_x1m')
    add('  %b_idx2 = or i32 %b_lo2, %b_hi2s')
    add('  %b_f2 = uitofp i32 %b_idx2 to float')
    add('  %b_s2 = call float @dx.op.tertiary.f32(i32 46, float %b_f2, float 6.250000e-02, float 3.125000e-02)')
    add('  %b_t2 = fadd fast float %b_s2, %t_jit')
    add('  %b_fr2 = call float @dx.op.unary.f32(i32 22, float %b_t2)')
    add('  %step_jit = fmul fast float %b_fr2, 2.000000e+00')
    add('  br label %jit_done')
    add('')
    add('jit_done:')
    add('  %phi0 = phi float [ %phi_jit, %do_jit ], [ 0.000000e+00, %do_ao ]')
    add('  %step0 = phi float [ %step_jit, %do_jit ], [ 1.000000e+00, %do_ao ]')

    # Depth-based radius & falloff ramp (exact original thresholds)
    add('  %z_gt5 = fcmp fast ogt float %zc, 5.000000e+00')
    add('  br i1 %z_gt5, label %r_gt5, label %r_m1')
    add('r_gt5:')
    add('  %z5 = fadd fast float %zc, -5.000000e+00')
    add('  %z5s = fmul fast float %z5, 0x3FB99999A0000000')
    add('  %md1 = call float @dx.op.unary.f32(i32 7, float %z5s)')
    add('  br label %r_m1')
    add('r_m1:')
    add('  %md_a = phi float [ %md1, %r_gt5 ], [ 0.000000e+00, %jit_done ]')
    add('  %z_gt15 = fcmp fast ogt float %zc, 1.500000e+01')
    add('  br i1 %z_gt15, label %r_gt15, label %r_m2')
    add('r_gt15:')
    add('  %z15 = fadd fast float %zc, -1.500000e+01')
    add('  %z15s = fmul fast float %z15, 0x3FB99999A0000000')
    add('  %z15c = call float @dx.op.unary.f32(i32 7, float %z15s)')
    add('  %rad1 = fadd fast float %z15c, 0x3FD99999A0000000')
    add('  br label %r_m2')
    add('r_m2:')
    add('  %rad_a = phi float [ %rad1, %r_gt15 ], [ 0x3FD99999A0000000, %r_m1 ]')
    add('  %md_b = phi float [ 1.500000e+00, %r_gt15 ], [ %md_a, %r_m1 ]')
    add('  %z_gt50 = fcmp fast ogt float %zc, 5.000000e+01')
    add('  br i1 %z_gt50, label %r_gt50, label %r_done')
    add('r_gt50:')
    add('  %z50 = fadd fast float %zc, -5.000000e+01')
    add('  %z50a = fmul fast float %z50, 0x3F7B4E81C0000000')
    add('  %z50ac = call float @dx.op.unary.f32(i32 7, float %z50a)')
    add('  %md2 = call float @dx.op.tertiary.f32(i32 46, float %z50ac, float 4.000000e+01, float 1.500000e+00)')
    add('  %z50b = fmul fast float %z50, 0x3F999999A0000000')
    add('  %z50bc = call float @dx.op.unary.f32(i32 7, float %z50b)')
    add('  %rad2 = call float @dx.op.tertiary.f32(i32 46, float %z50bc, float 0x4021333340000000, float 0x3FF6666660000000)')
    add('  br label %r_done')
    add('r_done:')
    add('  %rad = phi float [ %rad2, %r_gt50 ], [ %rad_a, %r_m2 ]')
    add('  %max_d = phi float [ %md2, %r_gt50 ], [ %md_b, %r_m2 ]')
    add(f'  %cone_r = fmul fast float %rad, {invk_lit}')

    # Shared hoisted projection/reconstruction constants (minimal VGPR footprint!)
    add('  %st_tanX = select i1 %left_orig, float %l_tanX, float %r_tanX')
    add('  %st_tanY = select i1 %left_orig, float %l_tanY, float %r_tanY')
    add('  %p_tanX = select i1 %asym.ao.hon, float %st_tanX, float %tanX')
    add('  %p_tanY = select i1 %asym.ao.hon, float %st_tanY, float %tanY')
    add('  %inv_pTanX = fdiv fast float 1.000000e+00, %p_tanX')
    add('  %inv_pTanY = fdiv fast float 1.000000e+00, %p_tanY')
    add('  %sub_ratio_x = fmul fast float %subW, %invW')
    add('  %sub_ratio_y = fmul fast float %subH, %invH')
    add('  %half_mul = select i1 %asym.ao.hon, float 5.000000e-01, float 1.000000e+00')
    add('  %right_off = select i1 %left_orig, float 0.000000e+00, float 5.000000e-01')
    add('  %half_off = select i1 %asym.ao.hon, float %right_off, float 0.000000e+00')
    add('  %ux_base = fmul fast float %sub_ratio_x, %half_mul')
    add('  %u_s0 = fmul fast float %ux_base, 5.000000e-01')
    add('  %u_proj_mul = fmul fast float %u_s0, %inv_pTanX')
    add('  %cx_h = call float @dx.op.tertiary.f32(i32 46, float %cx, float 5.000000e-01, float 5.000000e-01)')
    add('  %u_b0 = call float @dx.op.tertiary.f32(i32 46, float %cx_h, float %ux_base, float %half_off)')
    add('  %u_proj_bias = fsub fast float %u_b0, %u_pix')
    add('  %v_s0 = fmul fast float %sub_ratio_y, -5.000000e-01')
    add('  %v_proj_mul = fmul fast float %v_s0, %inv_pTanY')
    add('  %cy_h = call float @dx.op.tertiary.f32(i32 46, float %cy, float 5.000000e-01, float 5.000000e-01)')
    add('  %v_b0 = fmul fast float %cy_h, %sub_ratio_y')
    add('  %v_proj_bias = fsub fast float %v_b0, %v_pix')

    add('  %sx_mul = fmul fast float %two_w_scale, %tanX')
    add('  %sy_mul = fmul fast float %two_h_scale, %tanY')
    add('  %one_p_cx = fadd fast float %cx, 1.000000e+00')
    add('  %one_p_cy = fadd fast float %cy, 1.000000e+00')
    add('  %cx_bias = fmul fast float %tanX, %one_p_cx')
    add('  %cy_bias = fmul fast float %tanY, %one_p_cy')
    add('  %neg_cx_bias = fsub fast float -0.000000e+00, %cx_bias')
    add('  %neg_cy_bias = fsub fast float -0.000000e+00, %cy_bias')
    add('  %offa2 = select i1 %asym.ao.left, float 0.000000e+00, float 1.000000e+00')
    add('  %ul_scale = select i1 %asym.ao.hon, float 2.000000e+00, float 1.000000e+00')
    add('  %neg_offa2 = fsub fast float -0.000000e+00, %offa2')
    add('  %ul_bias = select i1 %asym.ao.hon, float %neg_offa2, float 0.000000e+00')
    add('  %sx_mul_ul = fmul fast float %sx_mul, %ul_scale')

    # Conservative pixel-level interior test: guarantees ALL N cones x K samples stay strictly inside
    # own eye u_loc in [0, 1) and v in [0, 1], so interior pixels (~85-90%) skip ALL cross-eye math,
    # skip `kh` fdiv, and run a minimal-VGPR straight-line loop!
    #   max |du_loc| <= (cone_r * (1 + |Px/zc|) / (zc - cone_r)) * (ul_scale * |u_proj_mul|) + |u_proj_bias + u_proj_mul*(Px/zc)|*ul_scale
    add('  %two_cr = fmul fast float %cone_r, 2.000000e+00')
    add('  %z_safe = fcmp fast ogt float %zc, %two_cr')
    add('  %z_min0 = fsub fast float %zc, %cone_r')
    add(f'  %z_min = call float @dx.op.binary.f32(i32 35, float %z_min0, float {flt(1e-4)})')
    add('  %inv_zmin = fdiv fast float 1.000000e+00, %z_min')
    add('  %inv_zc = fdiv fast float 1.000000e+00, %zc')
    add('  %px_oz = fmul fast float %Px, %inv_zc')
    add('  %py_oz = fmul fast float %Py_up, %inv_zc')
    add('  %apx_oz = call float @dx.op.unary.f32(i32 6, float %px_oz)')
    add('  %apy_oz = call float @dx.op.unary.f32(i32 6, float %py_oz)')
    add('  %fx_m = fadd fast float %apx_oz, 1.000000e+00')
    add('  %fy_m = fadd fast float %apy_oz, 1.000000e+00')
    add('  %cr_iz = fmul fast float %cone_r, %inv_zmin')
    add('  %ex_max = fmul fast float %cr_iz, %fx_m')
    add('  %ey_max = fmul fast float %cr_iz, %fy_m')
    add('  %umul_loc = fmul fast float %u_proj_mul, %ul_scale')
    add('  %aumul = call float @dx.op.unary.f32(i32 6, float %umul_loc)')
    add('  %avmul = call float @dx.op.unary.f32(i32 6, float %v_proj_mul)')
    # Include any residual |u_end(0) - u_pix| if p_tan != tan or DRS shift exists
    add('  %du_zero = call float @dx.op.tertiary.f32(i32 46, float %px_oz, float %u_proj_mul, float %u_proj_bias)')
    add('  %dv_zero = call float @dx.op.tertiary.f32(i32 46, float %py_oz, float %v_proj_mul, float %v_proj_bias)')
    add('  %adu_z = call float @dx.op.unary.f32(i32 6, float %du_zero)')
    add('  %adv_z = call float @dx.op.unary.f32(i32 6, float %dv_zero)')
    add('  %adu_zloc = fmul fast float %adu_z, %ul_scale')
    add('  %du_bnd0 = call float @dx.op.tertiary.f32(i32 46, float %ex_max, float %aumul, float %adu_zloc)')
    add('  %dv_bnd0 = call float @dx.op.tertiary.f32(i32 46, float %ey_max, float %avmul, float %adv_z)')
    add(f'  %step_last = fadd fast float %step0, {flt(float(samples - 1))}')
    add(f'  %mu = call float @dx.op.tertiary.f32(i32 46, float %du_bnd0, float %step_last, float {flt(0.002)})')
    add(f'  %mv = call float @dx.op.tertiary.f32(i32 46, float %dv_bnd0, float %step_last, float {flt(0.002)})')
    add('  %ul_pix = call float @dx.op.tertiary.f32(i32 46, float %u_pix, float %ul_scale, float %ul_bias)')
    add('  %mu_hi = fsub fast float 1.000000e+00, %mu')
    add('  %mv_hi = fsub fast float 1.000000e+00, %mv')
    add('  %pi_u0 = fcmp fast ogt float %ul_pix, %mu')
    add('  %pi_u1 = fcmp fast olt float %ul_pix, %mu_hi')
    add('  %pi_v0 = fcmp fast ogt float %v_pix, %mv')
    add('  %pi_v1 = fcmp fast olt float %v_pix, %mv_hi')
    add('  %pi_u = and i1 %pi_u0, %pi_u1')
    add('  %pi_v = and i1 %pi_v0, %pi_v1')
    add('  %pi_uv = and i1 %pi_u, %pi_v')
    add('  %is_interior = and i1 %z_safe, %pi_uv')
    add('  br i1 %is_interior, label %int_hdr, label %brd_pre')
    add('')

    eps_d2 = flt(1e-20)

    # ==================== PATH A: INTERIOR PIXELS (~85-90%, ZERO cross-eye VGPRs/branches!) ====================
    add('int_hdr:')
    add('  %i_ao = phi float [ 0.000000e+00, %r_done ], [ %i_ao_next, %int_hdr ]')
    add('  %i_bnx = phi float [ 0.000000e+00, %r_done ], [ %i_bnx_next, %int_hdr ]')
    add('  %i_bny = phi float [ 0.000000e+00, %r_done ], [ %i_bny_next, %int_hdr ]')
    add('  %i_bnz = phi float [ 0.000000e+00, %r_done ], [ %i_bnz_next, %int_hdr ]')
    add('  %i_cif = phi float [ 5.000000e-01, %r_done ], [ %i_ci_f_next, %int_hdr ]')
    add('  %i_ci = phi i32 [ 0, %r_done ], [ %i_ci_next, %int_hdr ]')

    add(f'  %i_phi = call float @dx.op.tertiary.f32(i32 46, float %i_cif, float {dphi_use}, float %phi0)')
    add('  %i_sin = call float @dx.op.unary.f32(i32 13, float %i_phi)')
    add('  %i_cos = call float @dx.op.unary.f32(i32 12, float %i_phi)')
    add('  %i_crc = fmul fast float %i_cos, %cone_r')
    add('  %i_crs = fmul fast float %i_sin, %cone_r')
    add('  %i_ox0 = fmul fast float %i_crc, %Tx')
    add('  %i_oz0 = fmul fast float %i_crc, %Tz')
    add('  %i_ox1 = fmul fast float %i_crs, %Bx')
    add('  %i_oy = fmul fast float %i_crs, %By')
    add('  %i_oz1 = fmul fast float %i_crs, %Bz')
    add('  %i_ox = fsub fast float %i_ox0, %i_ox1')
    add('  %i_oz = fadd fast float %i_oz0, %i_oz1')
    add('  %i_ex = fadd fast float %i_ox, %Px')
    add('  %i_ey = fadd fast float %i_oy, %Py_up')
    add('  %i_ezp = fsub fast float %zc, %i_oz')
    add('  %i_ivez = fdiv fast float 1.000000e+00, %i_ezp')
    add('  %i_exz = fmul fast float %i_ex, %i_ivez')
    add('  %i_eyz = fmul fast float %i_ey, %i_ivez')
    add('  %i_du = call float @dx.op.tertiary.f32(i32 46, float %i_exz, float %u_proj_mul, float %u_proj_bias)')
    add('  %i_dv = call float @dx.op.tertiary.f32(i32 46, float %i_eyz, float %v_proj_mul, float %v_proj_bias)')

    # Analytic h_plane = (nv_zero || s*cone_r >= |P|) ? 1.0 : s * rsqrt(s*s + 1.0)
    add('  %i_s0 = fmul fast float %i_cos, %nt')
    add('  %i_s = call float @dx.op.tertiary.f32(i32 46, float %i_sin, float %nb, float %i_s0)')
    add('  %i_s2p1 = call float @dx.op.tertiary.f32(i32 46, float %i_s, float %i_s, float 1.000000e+00)')
    add('  %i_rsq = call float @dx.op.unary.f32(i32 25, float %i_s2p1)')
    add('  %i_hc = fmul fast float %i_s, %i_rsq')
    add('  %i_scr = fmul fast float %i_s, %cone_r')
    add('  %i_tle = fcmp fast oge float %i_scr, %dot_V_P')
    add('  %i_open = or i1 %nv_zero, %i_tle')
    add('  %i_hpl = select i1 %i_open, float 1.000000e+00, float %i_hc')

    # Affine sample rays + 2-ahead pipelined textureGathers (1 basic block, ZERO branches!)
    add('  %i_u0 = call float @dx.op.tertiary.f32(i32 46, float %i_du, float %step0, float %u_pix)')
    add('  %i_v0 = call float @dx.op.tertiary.f32(i32 46, float %i_dv, float %step0, float %v_pix)')
    add('  %i_ul0 = call float @dx.op.tertiary.f32(i32 46, float %i_u0, float %ul_scale, float %ul_bias)')
    add('  %i_xd0 = call float @dx.op.tertiary.f32(i32 46, float %sx_mul, float %i_ul0, float %neg_cx_bias)')
    add('  %i_dxd = fmul fast float %sx_mul_ul, %i_du')
    add('  %i_yd0 = call float @dx.op.tertiary.f32(i32 46, float %sy_mul, float %i_v0, float %neg_cy_bias)')
    add('  %i_dyd = fmul fast float %sy_mul, %i_dv')
    add('  %i_rd0a = fmul fast float %i_xd0, %Vx')
    add('  %i_rd0b = fmul fast float %i_yd0, %Vy')
    add('  %i_rd0c = fsub fast float %i_rd0a, %i_rd0b')
    add('  %i_rd0 = fsub fast float %i_rd0c, %Vz')
    add('  %i_drda = fmul fast float %i_dxd, %Vx')
    add('  %i_drdb = fmul fast float %i_dyd, %Vy')
    add('  %i_drd = fsub fast float %i_drda, %i_drdb')

    i_hmin = emit_pipelined_fast_samples(add, 'i_', samples, eps_d2)
    emit_cone_accum(add, 'i_', i_hmin, '%i_cos', '%i_sin',
                    '%i_ao', '%i_bnx', '%i_bny', '%i_bnz',
                    '%i_ci', '%i_cif', dphi_use, trip_use, 'cone_exit', 'int_hdr')
    add('')

    # ==================== PATH B: BORDER / SEAM PIXELS (~10-15%, exact cross-eye!) ====================
    add('brd_pre:')
    # Load sep & compute kh ONLY for border/seam pixels (zero cost on interior pixels!)
    add('  %cb14f = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 14)')
    add('  %sep0 = extractvalue %dx.types.CBufRet.f32 %cb14f, 3')
    add('  %nsep = fsub fast float -0.000000e+00, %sep0')
    add('  %sep = select i1 %asym.ao.left, float %sep0, float %nsep')
    add('  %offb = select i1 %asym.ao.left, float 5.000000e-01, float 0.000000e+00')
    add('  %one_p_cbx = fadd fast float %cbx, 1.000000e+00')
    add('  %cbx_bias = fmul fast float %tanX, %one_p_cbx')
    add('  %neg_cbx_bias = fsub fast float -0.000000e+00, %cbx_bias')
    add('  %kab = fdiv fast float %sep, %tanX_zc')
    add('  %kc = fsub fast float %cbx, %cx')
    add('  %kk = fsub fast float %kc, %kab')
    add('  %kh = fmul fast float %kk, 5.000000e-01')
    add('  br label %brd_hdr')
    add('')

    add('brd_hdr:')
    add('  %b_ao = phi float [ 0.000000e+00, %brd_pre ], [ %b_ao_next, %brd_latch ]')
    add('  %b_bnx = phi float [ 0.000000e+00, %brd_pre ], [ %b_bnx_next, %brd_latch ]')
    add('  %b_bny = phi float [ 0.000000e+00, %brd_pre ], [ %b_bny_next, %brd_latch ]')
    add('  %b_bnz = phi float [ 0.000000e+00, %brd_pre ], [ %b_bnz_next, %brd_latch ]')
    add('  %b_cif = phi float [ 5.000000e-01, %brd_pre ], [ %b_ci_f_next, %brd_latch ]')
    add('  %b_ci = phi i32 [ 0, %brd_pre ], [ %b_ci_next, %brd_latch ]')

    add(f'  %b_phi = call float @dx.op.tertiary.f32(i32 46, float %b_cif, float {dphi_use}, float %phi0)')
    add('  %b_sin = call float @dx.op.unary.f32(i32 13, float %b_phi)')
    add('  %b_cos = call float @dx.op.unary.f32(i32 12, float %b_phi)')
    add('  %b_crc = fmul fast float %b_cos, %cone_r')
    add('  %b_crs = fmul fast float %b_sin, %cone_r')
    add('  %b_ox0 = fmul fast float %b_crc, %Tx')
    add('  %b_oz0 = fmul fast float %b_crc, %Tz')
    add('  %b_ox1 = fmul fast float %b_crs, %Bx')
    add('  %b_oy = fmul fast float %b_crs, %By')
    add('  %b_oz1 = fmul fast float %b_crs, %Bz')
    add('  %b_ox = fsub fast float %b_ox0, %b_ox1')
    add('  %b_oz = fadd fast float %b_oz0, %b_oz1')
    add('  %b_ex = fadd fast float %b_ox, %Px')
    add('  %b_ey = fadd fast float %b_oy, %Py_up')
    add('  %b_ezp = fsub fast float %zc, %b_oz')
    add('  %b_ivez = fdiv fast float 1.000000e+00, %b_ezp')
    add('  %b_exz = fmul fast float %b_ex, %b_ivez')
    add('  %b_eyz = fmul fast float %b_ey, %b_ivez')
    add('  %b_du = call float @dx.op.tertiary.f32(i32 46, float %b_exz, float %u_proj_mul, float %u_proj_bias)')
    add('  %b_dv = call float @dx.op.tertiary.f32(i32 46, float %b_eyz, float %v_proj_mul, float %v_proj_bias)')

    add('  %b_s0 = fmul fast float %b_cos, %nt')
    add('  %b_s = call float @dx.op.tertiary.f32(i32 46, float %b_sin, float %nb, float %b_s0)')
    add('  %b_s2p1 = call float @dx.op.tertiary.f32(i32 46, float %b_s, float %b_s, float 1.000000e+00)')
    add('  %b_rsq = call float @dx.op.unary.f32(i32 25, float %b_s2p1)')
    add('  %b_hc = fmul fast float %b_s, %b_rsq')
    add('  %b_scr = fmul fast float %b_s, %cone_r')
    add('  %b_tle = fcmp fast oge float %b_scr, %dot_V_P')
    add('  %b_open = or i1 %nv_zero, %b_tle')
    add('  %b_hpl = select i1 %b_open, float 1.000000e+00, float %b_hc')

    add('  %b_u0 = call float @dx.op.tertiary.f32(i32 46, float %b_du, float %step0, float %u_pix)')
    add('  %b_v0 = call float @dx.op.tertiary.f32(i32 46, float %b_dv, float %step0, float %v_pix)')
    add('  br label %edge_loop')
    add('')

    # Compact inner loop with exact stereo cross-eye & offscreen clamp (handles ALL cones on border pixels!)
    add('edge_loop:')
    add('  %ek = phi i32 [ 0, %brd_hdr ], [ %ek_next, %edge_loop ]')
    add('  %eh_cur = phi float [ 1.000000e+00, %brd_hdr ], [ %eh_next, %edge_loop ]')
    add('  %eu = phi float [ %b_u0, %brd_hdr ], [ %eu_next, %edge_loop ]')
    add('  %ev = phi float [ %b_v0, %brd_hdr ], [ %ev_next, %edge_loop ]')
    add('  %e_ue = fmul fast float %eu, 2.000000e+00')
    add('  %e_ua = fsub fast float %e_ue, %offa2')
    add('  %e_lo = fcmp fast olt float %e_ua, 0.000000e+00')
    add('  %e_hi = fcmp fast ogt float %e_ua, 1.000000e+00')
    add('  %e_ob = or i1 %e_lo, %e_hi')
    add('  %e_x = and i1 %e_ob, %stereo_on')
    add('  %e_ub = fadd fast float %e_ua, %kh')
    add('  %e_uf = call float @dx.op.tertiary.f32(i32 46, float %e_ub, float 5.000000e-01, float %offb)')
    add('  %e_ug = select i1 %e_x, float %e_uf, float %eu')
    add('  %e_bl = fcmp fast olt float %e_ub, 0.000000e+00')
    add('  %e_bh = fcmp fast ogt float %e_ub, 1.000000e+00')
    add('  %e_vl = fcmp fast olt float %ev, 0.000000e+00')
    add('  %e_vh = fcmp fast ogt float %ev, 1.000000e+00')
    add('  %e_b1 = or i1 %e_bl, %e_bh')
    add('  %e_voff = or i1 %e_vl, %e_vh')
    add('  %e_bo = or i1 %e_b1, %e_voff')
    add('  %e_ul = fcmp fast olt float %eu, 0.000000e+00')
    add('  %e_uh = fcmp fast ogt float %eu, 1.000000e+00')
    add('  %e_uoff = or i1 %e_ul, %e_uh')
    add('  %e_orig_off = or i1 %e_uoff, %e_voff')
    add('  %e_off = select i1 %e_x, i1 %e_bo, i1 %e_orig_off')
    add('  %eg = call %dx.types.ResRet.f32 @dx.op.textureGather.f32(i32 73, %dx.types.Handle %3, %dx.types.Handle %4, float %e_ug, float %ev, float undef, float undef, i32 0, i32 0, i32 0)')
    add('  %eg0 = extractvalue %dx.types.ResRet.f32 %eg, 0')
    add('  %eg1 = extractvalue %dx.types.ResRet.f32 %eg, 1')
    add('  %eg2 = extractvalue %dx.types.ResRet.f32 %eg, 2')
    add('  %eg3 = extractvalue %dx.types.ResRet.f32 %eg, 3')
    add('  %em0 = call float @dx.op.binary.f32(i32 35, float %eg2, float %eg3)')
    add('  %em1 = call float @dx.op.binary.f32(i32 35, float %eg1, float %em0)')
    add('  %ez = call float @dx.op.binary.f32(i32 35, float %eg0, float %em1)')
    add('  %e_ug2 = fmul fast float %e_ug, 2.000000e+00')
    add('  %e_frc = call float @dx.op.unary.f32(i32 22, float %e_ug2)')
    add('  %e_uloc = select i1 %asym.ao.hon, float %e_frc, float %e_ug')
    add('  %e_neg_cb = select i1 %e_x, float %neg_cbx_bias, float %neg_cx_bias')
    add('  %e_dx_s = select i1 %e_x, float %sep, float 0.000000e+00')
    add('  %e_xd = call float @dx.op.tertiary.f32(i32 46, float %sx_mul, float %e_uloc, float %e_neg_cb)')
    add('  %e_yd = call float @dx.op.tertiary.f32(i32 46, float %sy_mul, float %ev, float %neg_cy_bias)')
    add('  %e_sx = call float @dx.op.tertiary.f32(i32 46, float %ez, float %e_xd, float %e_dx_s)')
    add('  %e_sy = fmul fast float %ez, %e_yd')
    add('  %e_nsy = fsub fast float -0.000000e+00, %e_sy')
    add('  %e_nz = fsub fast float -0.000000e+00, %ez')
    add('  %e_dotV = call float @dx.op.dot3.f32(i32 55, float %e_sx, float %e_nsy, float %e_nz, float %Vx, float %Vy, float %Vz)')
    add('  %e_num = fadd fast float %e_dotV, %neg_dot_V_P')
    add('  %e_dx = fsub fast float %Px, %e_sx')
    add('  %e_dy = fadd fast float %e_sy, %Py_up')
    add('  %e_dz = fsub fast float %ez, %zc')
    add('  %e_d2 = call float @dx.op.dot3.f32(i32 55, float %e_dx, float %e_dy, float %e_dz, float %e_dx, float %e_dy, float %e_dz)')
    add(f'  %e_d2s = call float @dx.op.binary.f32(i32 35, float %e_d2, float {eps_d2})')
    add('  %e_inv = call float @dx.op.unary.f32(i32 25, float %e_d2s)')
    add('  %e_cos0 = fmul fast float %e_num, %e_inv')
    add('  %e_cos = select i1 %e_off, float %b_hpl, float %e_cos0')
    add('  %e_dist = fmul fast float %e_d2, %e_inv')
    add('  %e_f0 = fsub fast float %e_dist, %max_d')
    add('  %e_fade = call float @dx.op.unary.f32(i32 7, float %e_f0)')
    add('  %e_diff = fsub fast float %b_hpl, %e_cos')
    add('  %e_val = call float @dx.op.tertiary.f32(i32 46, float %e_diff, float %e_fade, float %e_cos)')
    add('  %eh_next = call float @dx.op.binary.f32(i32 36, float %eh_cur, float %e_val)')
    add('  %eu_next = fadd fast float %eu, %b_du')
    add('  %ev_next = fadd fast float %ev, %b_dv')
    add('  %ek_next = add nuw nsw i32 %ek, 1')
    add(f'  %ek_done = icmp eq i32 %ek_next, {samples}')
    add('  br i1 %ek_done, label %brd_latch, label %edge_loop')
    add('')

    add('brd_latch:')
    emit_cone_accum(add, 'b_', '%eh_next', '%b_cos', '%b_sin',
                    '%b_ao', '%b_bnx', '%b_bny', '%b_bnz',
                    '%b_ci', '%b_cif', dphi_use, trip_use, 'cone_exit', 'brd_hdr')
    add('')

    # --- FINALIZE & STORE (joins Path A & Path B) ---
    add('cone_exit:')
    add('  %ao_sum = phi float [ %i_ao_next, %int_hdr ], [ %b_ao_next, %brd_latch ]')
    add('  %bnx_sum = phi float [ %i_bnx_next, %int_hdr ], [ %b_bnx_next, %brd_latch ]')
    add('  %bny_sum = phi float [ %i_bny_next, %int_hdr ], [ %b_bny_next, %brd_latch ]')
    add('  %bnz_sum = phi float [ %i_bnz_next, %int_hdr ], [ %b_bnz_next, %brd_latch ]')
    add('  %bn_l2 = call float @dx.op.dot3.f32(i32 55, float %bnx_sum, float %bny_sum, float %bnz_sum, float %bnx_sum, float %bny_sum, float %bnz_sum)')
    add('  %bn_il = call float @dx.op.unary.f32(i32 25, float %bn_l2)')
    add('  %bnx = fmul fast float %bn_il, %bnx_sum')
    add('  %bny = fmul fast float %bn_il, %bny_sum')
    add('  %bnz = fmul fast float %bn_il, %bnz_sum')
    add('  %t0x = fmul fast float %bnx, %Tx')
    add('  %t0z = fmul fast float %bnx, %Tz')
    add('  %t1x = fmul fast float %bny, %Bx')
    add('  %t1y = fmul fast float %bny, %By')
    add('  %t1z = fmul fast float %bny, %Bz')
    add('  %ox0 = fadd fast float %t0x, %t1x')
    add('  %oz0 = fsub fast float %t0z, %t1z')
    add('  %t2x = fmul fast float %bnz, %Vx')
    add('  %t2y = fmul fast float %Vy, %bnz')
    add('  %nt2y = fsub fast float -0.000000e+00, %t2y')
    add('  %t2z = fmul fast float %bnz, %Vz')
    add('  %ox = fsub fast float %ox0, %t2x')
    add('  %oy = fsub fast float %nt2y, %t1y')
    add('  %oz = fsub fast float %oz0, %t2z')
    add('  %ao_fin = fmul fast float %ao_sum, 0x3FC45F3060000000')
    add('  %enc_x = call float @dx.op.tertiary.f32(i32 46, float %ox, float 5.000000e-01, float 5.000000e-01)')
    add('  %enc_y = call float @dx.op.tertiary.f32(i32 46, float %oy, float -5.000000e-01, float 5.000000e-01)')
    add('  %enc_z = call float @dx.op.tertiary.f32(i32 46, float %oz, float 5.000000e-01, float 5.000000e-01)')
    add('  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %1, i32 %tx, i32 %ty, i32 undef, float %enc_x, float %enc_y, float %enc_z, float %ao_fin, i8 15)')
    add('  ret void')
    add('}')
    add('')

    add('declare i32 @dx.op.threadId.i32(i32, i32) #0')
    add('declare %dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32, %dx.types.Handle, i32, i32, i32, i32, i32, i32, i32) #1')
    add('declare float @dx.op.dot3.f32(i32, float, float, float, float, float, float) #0')
    add('declare float @dx.op.unary.f32(i32, float) #0')
    add('declare void @dx.op.textureStore.f32(i32, %dx.types.Handle, i32, i32, i32, float, float, float, float, i8) #2')
    add('declare %dx.types.ResRet.i32 @dx.op.textureLoad.i32(i32, %dx.types.Handle, i32, i32, i32, i32, i32, i32, i32) #1')
    add('declare %dx.types.ResRet.f32 @dx.op.textureGather.f32(i32, %dx.types.Handle, %dx.types.Handle, float, float, float, float, i32, i32, i32) #1')
    add('declare float @dx.op.binary.f32(i32, float, float) #0')
    add('declare float @dx.op.tertiary.f32(i32, float, float, float) #0')
    add('declare %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32, %dx.types.Handle, i32) #1')
    add('declare %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32, %dx.types.Handle, i32) #1')
    add('declare %dx.types.Handle @dx.op.createHandle(i32, i8, i32, i32, i1) #1')
    add('')
    add('attributes #0 = { nounwind readnone }')
    add('attributes #1 = { nounwind readonly }')
    add('attributes #2 = { nounwind }')
    add('')
    add('!llvm.ident = !{!0}')
    add('!dx.version = !{!1}')
    add('!dx.valver = !{!2}')
    add('!dx.shaderModel = !{!3}')
    add('!dx.resources = !{!4}')
    add('!dx.entryPoints = !{!17}')
    add('')
    add('!0 = !{!"clang version 3.7 (tags/RELEASE_370/final)"}')
    add('!1 = !{i32 1, i32 0}')
    add('!2 = !{i32 1, i32 6}')
    add('!3 = !{!"cs", i32 6, i32 0}')
    add('!4 = !{!5, !10, !13, !15}')
    add('!5 = !{!6, !8}')
    add('!6 = !{i32 0, %"class.Texture2D<float>"* undef, !"", i32 0, i32 0, i32 1, i32 2, i32 0, !7}')
    add('!7 = !{i32 0, i32 9}')
    add('!8 = !{i32 1, %"class.Texture2D<unsigned int>"* undef, !"", i32 0, i32 1, i32 1, i32 2, i32 0, !9}')
    add('!9 = !{i32 0, i32 5}')
    add('!10 = !{!11}')
    add('!11 = !{i32 0, %"class.RWTexture2D<vector<float, 4> >"* undef, !"", i32 0, i32 0, i32 1, i32 2, i1 false, i1 false, i1 false, !12}')
    add('!12 = !{i32 0, i32 14}')
    add('!13 = !{!14}')
    add(f'!14 = !{{i32 0, %hostlayout.CustomConstantBuffer* undef, !"", i32 0, i32 3, i32 1, i32 {cb3_size}, null}}')
    add('!15 = !{!16}')
    add('!16 = !{i32 0, %struct.SamplerState* undef, !"", i32 0, i32 0, i32 1, i32 0, null}')
    add('!17 = !{void ()* @cs_main_, !"cs_main_", null, !4, !18}')
    add('!18 = !{i32 4, !19}')
    add('!19 = !{i32 16, i32 16, i32 1}')
    return '\n'.join(lines) + '\n'


def build_one(source: bytes, cones: int, samples: int, foveated: bool) -> bytes:
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        orig_ir = ham.disassemble(source, work)
        opt_ir = emit_optimized_ir(orig_ir, cones, samples, foveated=foveated)
        container = ham.assemble(opt_ir, work)
    if dc.dxil_hash(container) != container[4:20]:
        raise RuntimeError('DXIL validator hash mismatch')
    return container


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('--shaders', type=Path, required=True, help='Dir with original 2.51 <fnv1a>.dxil shaders')
    ap.add_argument('--out-es', type=Path, required=True, help='Output dir for clean asym_ao_es twins')
    ap.add_argument('--out-fov', type=Path, required=True, help='Output dir for foveated asym_ao_es_fov twins')
    args = ap.parse_args()

    args.out_es.mkdir(parents=True, exist_ok=True)
    args.out_fov.mkdir(parents=True, exist_ok=True)
    failed = 0
    for key, (cones, samples, name) in CONES_251.items():
        src_path = args.shaders / f'{key:016x}.dxil'
        if not src_path.exists():
            print(f'MISSING {key:016x} {name}')
            failed += 1
            continue
        raw = src_path.read_bytes()
        if ham.fnv1a(raw) != key:
            raise RuntimeError(f'{src_path} hash mismatch')
        try:
            es_bytes = build_one(raw, cones, samples, foveated=False)
            fov_bytes = build_one(raw, cones, samples, foveated=True)
            (args.out_es / f'{key:016x}.dxil').write_bytes(es_bytes)
            (args.out_fov / f'{key:016x}.dxil').write_bytes(fov_bytes)
            print(f'OK {key:016x} {name}: orig={len(raw)}B -> es={len(es_bytes)}B, fov={len(fov_bytes)}B')
        except Exception as exc:
            print(f'FAIL {key:016x} {name}: {exc}')
            failed += 1
    return 1 if failed else 0


if __name__ == '__main__':
    raise SystemExit(main())
