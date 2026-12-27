"""DXIL optimizations for DPL (Decoupled Particle Lighting) Stages 4 & 5 (runtime group 11).

Two compute shaders in engine/staticshader_final.cache:

1. DPL Stage 4 — ClearDplTexture (59fd6d656dc8f302):
   - Vanilla clears the entire 2048x2048x2 R11G11B10F atlas (32 MB, Dispatch(128, 128, 1))
     every frame, even though Stage 5 (SDPLComputeLighting) overwrites 100% of every
     allocated LOD 0..5 tile texel (and particle VS applies a +0.5 texel inset so bilinear
     filtering never crosses tile borders).
   - Only LOD 6 rejected/overflow particles can read cleared texels, and Stage 1 assigns them
     tileIdx=0 -> atlas origin (0..128, 0..128, 0..1).
   - Early-exit groups with (groupId.x | groupId.y) >= 8 so only the 128x128x2 fallback
     region (128 KB = 0.39% of 32 MB) is cleared. 100% lossless.

2. DPL Stage 5 — SDPLComputeLighting (f6683cdf6641e03e):
   Preserves the existing near-plane clamp + /w4 perspective-divide fix (ManualSave-542) and
   applies:

   Level 1 (100% lossless):
   - Wave-uniform sun early-out BEFORE CSM cascade selection, 12-tap CSM PCF, 4+4 distant
     shadow cascades, and cloud shadow sample whenever sunColor == 0 or sun horizon
     smoothstep(cb13[0].z) == 0. Also skips cloud shadow sample when CSM/distant shadow == 0
     and skips sun BRDF tail when total sun shadow == 0.
   - Eliminates both [4 x float] stack allocas (%23, %24) in distant-shadow blend indexing,
     replacing 8 stores + 10 GEPs + 2 dynamic loads with a scalar 3-select chain.
   - In-frustum InvVP fast path (skips cb1[4..7] unproject + 3 fdivs when the texel is already
     inside the eye frustum) and deletes the redundant VP * InvVP roundtrip (%232..%250).
   - Single cb12[0] load shared between stereo normal orientation and view vector V; hoists
     loop-invariant NdotV, invWrap2 = 1/(wrap+1)^2, cb13[5].z, and cluster base index out of
     the local light loop.
   - Deletes the dead mono-cluster calculation in Engine Stereo (%1222..%1264).
   - Local light loop lazy t35 (LightParams, 128 B) loading:
     * Load only flags1 (offset 44) first -> skip non-particle lights ((flags1 & 1024) == 0)
       after 1 load instead of 16.
     * Load only pos (0) + invRadius (68) -> non-area lights outside radius
       (dist2 * invRadius^2 >= 1.00001) skip after 3 loads with zero sqrt/fdiv.
     * Load color (32) + packed (28) -> skip lights with neither diffuse nor specular, and
       jump straight to loop continuation when atten <= 0.
     * Sink direction (16), iesProfile (72), spot/area params (48, 80, 96), and all 6 shadow
       fields (12, 64, 76, 92, 112, 124) strictly into the branches that use them.
     * Replace 2x 10-inst Quake III rsqrt with hardware Rsqrt; remove duplicate area-light
       horizon block (%1860); skip GGX specular when specScale == 0 and diffuse when
       (flags1 & 2048) == 0; remove duplicate Saturate calls and uitofp/fptoui no-op.
   - Env probes: feed world position directly instead of unprojecting screen coords through
     2x 4x4 cb12 matrices (also avoids the ndc_z >= 0.9 FP-camera matrix mismatch on close
     particles), merge duplicate stereo/mono env-probe loops into one, delete 6 dead t37
     loads + 8 dead WaveAnyTrue calls, and simplify final clamp/scale.

   Level 2 (Binocular stereo reuse eye 1 -> eye 2, enabled by default):
   - In Engine Stereo (cb0[32].x != 0 && cb1[53].y != 0), world position, normal N (uses
     cb12[0]), view vector V (uses cb12[0]), sun/distant/cloud shadows, local light lists,
     and env probes are shared between Pass 1 (eye 1) and Pass 2 (eye 2). Because parallel
     stereo eyes share Y/Z/W planes and the left eye extends further left than the right eye,
     only texels past the left eye's right frustum edge (lcx > 0.995 * ndcMaxX * max(lcw, 0))
     can be visible exclusively to the right eye or require a right-eye right-edge clamp.
   - Both passes evaluate the exact same 2-row bitwise Left-Eye right-edge test against
     cb12[97] (clip.x) and cb12[100] (clip.w):
     * Pass 1 (eye == 1): writes u0[(x, y, 0)], and if !right_only also writes u0[(x, y, 1)].
     * Pass 2 (eye == 2): if !right_only, returns immediately after corner interpolation
       (~90-95% of Pass 2 waves including off-top/bottom/left fringes of large 64x64 fog
       billboards skip the entire lighting pipeline); only right-eye-only crescent texels
       execute Pass 2. Disjoint writes guarantee zero WAW race.
"""
import re
import struct

KEY_CLEAR = 0x59fd6d656dc8f302
KEY_LIGHT = 0xf6683cdf6641e03e


def _lit(v):
    v, = struct.unpack('<f', struct.pack('<f', v))
    return '0x%016X' % struct.unpack('<Q', struct.pack('<d', v))[0]


def optimize_clear_dpl(ir):
    """Early-exit ClearDplTexture groups outside the 128x128x2 LOD-6 fallback origin."""
    anchor = (
        '  %2 = call i32 @dx.op.groupId.i32(i32 94, i32 0)  ; GroupId(component)\n'
        '  %3 = call i32 @dx.op.groupId.i32(i32 94, i32 1)  ; GroupId(component)\n'
    )
    tail = (
        '  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %1, i32 %11, i32 %12, i32 %6, '
        'float 0.000000e+00, float 0.000000e+00, float 0.000000e+00, float 0.000000e+00, i8 15)'
        '  ; TextureStore(srv,coord0,coord1,coord2,value0,value1,value2,value3,mask)\n'
        '  ret void\n'
    )
    # Strip trailing comments variations cleanly by matching without comments.
    m_head = re.search(
        r'(?m)^  %2 = call i32 @dx\.op\.groupId\.i32\(i32 94, i32 0\).*\n'
        r'  %3 = call i32 @dx\.op\.groupId\.i32\(i32 94, i32 1\).*\n',
        ir,
    )
    m_ret = re.search(r'(?m)^  ret void\n\}', ir)
    if not m_head or not m_ret:
        raise ValueError('Unexpected ClearDplTexture (59fd6d656dc8f302) IR structure')
    body = ir[m_head.end():m_ret.start()]
    if body.count('@dx.op.textureStore.f32') != 4:
        raise ValueError('Expected 4 textureStore calls in ClearDplTexture')

    guard = (
        '  %dpl.gor = or i32 %2, %3\n'
        '  %dpl.in = icmp ult i32 %dpl.gor, 8\n'
        '  br i1 %dpl.in, label %dpl.clr, label %dpl.exit\n'
        '\n'
        'dpl.clr:\n'
    )
    epilogue = (
        '  br label %dpl.exit\n'
        '\n'
        'dpl.exit:\n'
        '  ret void\n}'
    )
    return ir[:m_head.end()] + guard + body + epilogue + ir[m_ret.end():]


def _name_unnamed_ssa(fn_ir):
    """Convert unnamed numeric LLVM SSA values/blocks (%N, '; <label>:N') to named (%vN, 'vN:')
    inside a function body so deleting/reordering instructions never breaks sequential numbering."""
    fn_ir = fn_ir.replace('define void @cs_main_() {\n', 'define void @cs_main_() {\nv0:\n', 1)
    # Strip inline comments first so ';' comments don't interfere, preserving label headers.
    out = []
    for line in fn_ir.splitlines(keepends=True):
        m = re.match(r'^; <label>:(\d+)\b', line)
        if m:
            out.append(f'v{m.group(1)}:\n')
            continue
        # Strip trailing '; ...' comment if present, rename %<digits> -> %v<digits>.
        code = line.split(';', 1)[0].rstrip()
        if code:
            code = re.sub(r'%(\d+)\b', r'%v\1', code)
            out.append(code + '\n')
        else:
            out.append('\n')
    return ''.join(out)


def _slice_between(ir, start_marker, end_marker, name):
    i = ir.find(start_marker)
    if i < 0:
        raise ValueError(f'Missing start anchor for {name}: {start_marker!r}')
    j = ir.find(end_marker, i + len(start_marker))
    if j < 0:
        raise ValueError(f'Missing end anchor for {name}: {end_marker!r}')
    return i, j


def optimize_lighting(ir, *, binocular=True):
    """Rewrite vanilla SDPLComputeLighting (f6683cdf6641e03e) with Level 1 (+ optional Level 2)."""
    # Verify expected handle bindings before touching anything.
    expected_handles = [
        '%1 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 1, i32 0, i32 0, i1 false)',   # u0
        '%3 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 10, i32 1, i1 false)',  # t1 SDPLTileData
        '%5 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 8, i32 64, i1 false)',  # t64 clouds
        '%6 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 7, i32 52, i1 false)',  # t52 IES
        '%7 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 6, i32 45, i1 false)',  # t45 envProbeTileMasks
        '%8 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 5, i32 42, i1 false)',  # t42 distant shadows
        '%9 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 4, i32 40, i1 false)',  # t40 local VSM
        '%10 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 3, i32 39, i1 false)', # t39 CSM
        '%11 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 2, i32 37, i1 false)', # t37 exposure
        '%12 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 1, i32 35, i1 false)', # t35 LightParams
        '%13 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 0, i32 34, i1 false)', # t34 clusterLightIndices
        '%14 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 3, i32 2, i32 11, i1 false)', # s11
        '%15 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 3, i32 1, i32 10, i1 false)', # s10
        '%16 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 3, i32 0, i32 9, i1 false)',  # s9
        '%18 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 2, i32 4, i32 13, i1 false)', # cb13
        '%19 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 2, i32 3, i32 2, i1 false)',  # cb2 ENV_PROBES
        '%20 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 2, i32 2, i32 12, i1 false)', # cb12 SharedPixelConsts
        '%21 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 2, i32 1, i32 1, i1 false)',  # cb1 CameraShaderConsts
        '%22 = call %dx.types.Handle @dx.op.createHandle(i32 57, i8 2, i32 0, i32 0, i1 false)',  # cb0 GlobalShaderConsts
    ]
    for h in expected_handles:
        if h not in ir:
            raise ValueError(f'Missing expected handle in SDPLComputeLighting: {h}')

    # 1. Remove the two [4 x float] stack allocas (%23, %24).
    alloca_block = (
        '  %23 = alloca [4 x float], align 4\n'
        '  %24 = alloca [4 x float], align 4\n'
    )
    if ir.count(alloca_block) != 1:
        raise ValueError('Expected [4 x float] allocas %23/%24 in SDPLComputeLighting')
    ir = ir.replace(alloca_block, '', 1)

    # 2. Extract untouched reusable verbatim regions from the original IR:
    #    - Prefix through end of entry block (`br i1 %68, label %69, label %2966, !dx.controlflow.hints !40`)
    #    - Normal calculation blocks (%277..%353)
    #    - CSM + distant shadow body (%354..%1009), patching out %23/%24 allocas and %203/%207/%211 -> %dpl.wx/y/z
    #    - Cloud shadow body (%1024..%1054), patching %203/%207/%211 -> %dpl.wx/y/z
    #    - Sun BRDF body (%1086..%1202)
    #    - Footer (after `}\n` of @cs_main_)
    p69, p273 = _slice_between(ir, '; <label>:69', '  %273 = icmp eq i32 %93, 2\n', 'tile-decode/clamp')
    p273_end, p354 = _slice_between(ir, '  %273 = icmp eq i32 %93, 2\n', '  %354 = fsub fast float %203, %261\n', 'normal-calc')
    p354_s, p1010 = _slice_between(ir, '  %354 = fsub fast float %203, %261\n', '  %1010 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %18, i32 0)', 'csm-distant')
    p1024, p1055 = _slice_between(ir, '  %1024 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle %20, i32 61)', '  %1055 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %20, i32 26)', 'cloud-shadow')
    p1086, p1203 = _slice_between(ir, '; <label>:1086', '; <label>:1203', 'sun-brdf')
    p_end_fn = ir.find('\n; <label>:2966')
    if p_end_fn < 0:
        raise ValueError('Missing exit label %2966')
    p_footer = ir.find('\n}\n', p_end_fn)
    if p_footer < 0:
        raise ValueError('Missing closing brace of @cs_main_')
    footer = ir[p_footer + 3:]

    prefix = ir[:p69]
    normal_body = ir[p273_end:p354]
    csm_distant_body = ir[p354_s:p1010]
    cloud_body = ir[p1024:p1055]
    sun_brdf_body = ir[p1086:p1203]

    # Patch %203/%207/%211 -> %dpl.wx/%dpl.wy/%dpl.wz in csm_distant_body and cloud_body.
    def _sub_wpos(s):
        for old_v, new_v in (('%203', '%dpl.wx'), ('%207', '%dpl.wy'), ('%211', '%dpl.wz')):
            s = re.sub(re.escape(old_v) + r'(?!\d)', new_v, s)
        return s

    csm_distant_body = _sub_wpos(csm_distant_body)
    cloud_body = _sub_wpos(cloud_body)

    # In csm_distant_body:
    # (a) The entry block %322 was split so the sun-active block is %dpl.sun_run; update the phi in %378
    #     from `[ 0, %322 ]` to `[ 0, %dpl.sun_run ]`.
    if csm_distant_body.count('[ 0, %322 ]') != 1:
        raise ValueError('Expected [ 0, %322 ] phi in %378')
    csm_distant_body = csm_distant_body.replace('[ 0, %322 ]', '[ 0, %dpl.sun_run ]', 1)

    # (b) Replace the %23/%24 alloca stores/GEPs/loads in %970 with a 3-select chain on %dpl.bi.
    alloca_pat = re.compile(
        r'  %984 = getelementptr inbounds \[4 x float\], \[4 x float\]\* %23, i32 0, i32 0\n'
        r'(?:  .*\n){19}'
        r'  %996 = select i1 %978, float %989, float %995\n'
    )
    if len(alloca_pat.findall(csm_distant_body)) != 1:
        raise ValueError('Expected exact %23/%24 alloca lookup block in %970')
    scalar_select_970 = (
        '  %dpl.bi = select i1 %978, i32 %971, i32 %730\n'
        '  %dpl.b0 = icmp eq i32 %dpl.bi, 0\n'
        '  %dpl.b1 = icmp eq i32 %dpl.bi, 1\n'
        '  %dpl.b2 = icmp eq i32 %dpl.bi, 2\n'
        '  %dpl.bs2 = select i1 %dpl.b2, float %982, float %983\n'
        '  %dpl.bs1 = select i1 %dpl.b1, float %981, float %dpl.bs2\n'
        '  %996 = select i1 %dpl.b0, float %980, float %dpl.bs1\n'
    )
    csm_distant_body = alloca_pat.sub(scalar_select_970, csm_distant_body, count=1)

    # (c) In normal_body: preds of %277 and %304 become %dpl.wpos_done (not %269), and %322
    #     ends cleanly right after %353 without falling into %354.
    normal_body = normal_body.replace('; preds = %269', '; preds = %dpl.wpos_done')

    # (d) In cloud_body: skip cloud shadow sample when %1023 == 0 (already fully shadowed by CSM/distant)
    #     because FMin(cloudShadow, 0.0) <= 0.0 makes %1091 false regardless.
    cloud_branch = '  %1026 = icmp eq i32 %1025, 0\n  br i1 %1026, label %1052, label %1027, !dx.controlflow.hints !56\n'
    if cloud_body.count(cloud_branch) != 1:
        raise ValueError('Expected cloud shadow branch in %1008')
    cloud_body = cloud_body.replace(
        cloud_branch,
        '  %1026 = icmp eq i32 %1025, 0\n'
        '  %dpl.czero = fcmp fast ole float %1023, 0.000000e+00\n'
        '  %dpl.cskip = or i1 %1026, %dpl.czero\n'
        '  br i1 %dpl.cskip, label %1052, label %1027, !dx.controlflow.hints !56\n',
        1,
    )

    # (e) In sun_brdf_body:
    #     - Entry comes straight from %1052 (sunColor already checked > 0 in %322!)
    #     - If %1054 <= 0.0 (%1091 false), branch straight to %1203 (skipping %1189 cb13[4] load + 0*mul!).
    #     - Reuse hoisted %dpl.ndotv instead of recomputing %1148..%1150, and hoisted %dpl.invwrap2
    #       instead of recomputing %1166..%1168 (fdiv!), and remove duplicate Saturate(%1169).
    if sun_brdf_body.count('br i1 %1091, label %1092, label %1189') != 1:
        raise ValueError('Expected sun shadow check branch in %1086')
    sun_brdf_body = sun_brdf_body.replace(
        'br i1 %1091, label %1092, label %1189',
        'br i1 %1091, label %1092, label %1203',
        1,
    )
    sun_brdf_body = sun_brdf_body.replace(
        '; <label>:1189                                    ; preds = %1092, %1086\n'
        '  %1190 = phi float [ %1184, %1092 ], [ 0.000000e+00, %1086 ]\n'
        '  %1191 = phi float [ %1186, %1092 ], [ 0.000000e+00, %1086 ]\n'
        '  %1192 = phi float [ %1188, %1092 ], [ 0.000000e+00, %1086 ]\n'
        '  %1193 = phi float [ %1180, %1092 ], [ 0.000000e+00, %1086 ]\n'
        '  %1194 = phi float [ %1181, %1092 ], [ 0.000000e+00, %1086 ]\n'
        '  %1195 = phi float [ %1182, %1092 ], [ 0.000000e+00, %1086 ]\n',
        '; <label>:1189                                    ; preds = %1092\n',
        1,
    )
    for old_v, new_v in (
        ('%1190', '%1184'), ('%1191', '%1186'), ('%1192', '%1188'),
        ('%1193', '%1180'), ('%1194', '%1181'), ('%1195', '%1182'),
    ):
        sun_brdf_body = re.sub(re.escape(old_v) + r'(?!\d)', new_v, sun_brdf_body)
    sun_brdf_body = re.sub(
        r'  %1148 = call float @dx\.op\.dot3\.f32\(.*\n'
        r'  %1149 = call float @dx\.op\.binary\.f32\(.*\n'
        r'  %1150 = call float @dx\.op\.binary\.f32\(.*\n',
        '',
        sun_brdf_body,
        count=1,
    )
    sun_brdf_body = sun_brdf_body.replace('%1153 = fadd fast float %1150, %1136', '%1153 = fadd fast float %dpl.ndotv, %1136', 1)
    sun_brdf_body = re.sub(
        r'  %1166 = fadd fast float %73, 1\.000000e\+00\n'
        r'  %1167 = fmul fast float %1166, %1166\n'
        r'  %1168 = fdiv fast float %1165, %1167\n'
        r'  %1169 = call float @dx\.op\.unary\.f32\(i32 7, float %1168\).*\n'
        r'  %1170 = call float @dx\.op\.unary\.f32\(i32 7, float %1169\).*\n',
        '  %1168 = fmul fast float %1165, %dpl.invwrap2\n'
        '  %1169 = call float @dx.op.unary.f32(i32 7, float %1168)\n',
        sun_brdf_body,
        count=1,
    )
    sun_brdf_body = re.sub(r'%1170(?!\d)', '%1169', sun_brdf_body)

    # ---- SECTION A: Tile decode + binocular stereo reuse + frustum clamp/fast-path + N/V + sun gate ----
    if binocular:
        binoc_ir = f"""  %dpl.st_on = and i1 %dpl.is_eye, %dpl.is_stmode
  br i1 %dpl.st_on, label %dpl.binoc, label %dpl.binoc_done

dpl.binoc:
  %dpl.l0 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %20, i32 97)
  %dpl.l00 = extractvalue %dx.types.CBufRet.f32 %dpl.l0, 0
  %dpl.l01 = extractvalue %dx.types.CBufRet.f32 %dpl.l0, 1
  %dpl.l02 = extractvalue %dx.types.CBufRet.f32 %dpl.l0, 2
  %dpl.l03 = extractvalue %dx.types.CBufRet.f32 %dpl.l0, 3
  %dpl.l3 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %20, i32 100)
  %dpl.l30 = extractvalue %dx.types.CBufRet.f32 %dpl.l3, 0
  %dpl.l31 = extractvalue %dx.types.CBufRet.f32 %dpl.l3, 1
  %dpl.l32 = extractvalue %dx.types.CBufRet.f32 %dpl.l3, 2
  %dpl.l33 = extractvalue %dx.types.CBufRet.f32 %dpl.l3, 3
  %dpl.lcx0 = fmul fast float %123, %dpl.l00
  %dpl.lcx1 = call float @dx.op.tertiary.f32(i32 46, float %124, float %dpl.l01, float %dpl.lcx0)
  %dpl.lcx2 = call float @dx.op.tertiary.f32(i32 46, float %125, float %dpl.l02, float %dpl.lcx1)
  %dpl.lcx = fadd fast float %dpl.lcx2, %dpl.l03
  %dpl.lcw0 = fmul fast float %123, %dpl.l30
  %dpl.lcw1 = call float @dx.op.tertiary.f32(i32 46, float %124, float %dpl.l31, float %dpl.lcw0)
  %dpl.lcw2 = call float @dx.op.tertiary.f32(i32 46, float %125, float %dpl.l32, float %dpl.lcw1)
  %dpl.lcw = fadd fast float %dpl.lcw2, %dpl.l33
  %dpl.lcwp = call float @dx.op.binary.f32(i32 35, float %dpl.lcw, float 0.000000e+00)
  %dpl.lwx = fmul fast float %133, {_lit(0.995)}
  %dpl.lmx = fmul fast float %dpl.lwx, %dpl.lcwp
  %dpl.re_only = fcmp fast ogt float %dpl.lcx, %dpl.lmx
  %dpl.inL = xor i1 %dpl.re_only, true
  %dpl.is_e2 = icmp eq i32 %55, 2
  %dpl.skip_e2 = and i1 %dpl.is_e2, %dpl.inL
  %dpl.is_e1 = icmp eq i32 %55, 1
  %dpl.e1_cp = and i1 %dpl.is_e1, %dpl.inL
  br i1 %dpl.skip_e2, label %2966, label %dpl.binoc_done

dpl.binoc_done:
  %dpl.copy_e2 = phi i1 [ %dpl.e1_cp, %dpl.binoc ], [ false, %69 ]
"""
    else:
        binoc_ir = """  br label %dpl.binoc_done

dpl.binoc_done:
"""

    section_a = f"""; <label>:69                                      ; preds = %0
  %70 = mul i32 %27, 11916
  %71 = add i32 %70, %37
  %76 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %3, i32 %71, i32 0)
  %77 = extractvalue %dx.types.ResRet.f32 %76, 0
  %78 = extractvalue %dx.types.ResRet.f32 %76, 1
  %79 = extractvalue %dx.types.ResRet.f32 %76, 2
  %80 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %3, i32 %71, i32 12)
  %81 = extractvalue %dx.types.ResRet.f32 %80, 0
  %82 = extractvalue %dx.types.ResRet.f32 %80, 1
  %83 = extractvalue %dx.types.ResRet.f32 %80, 2
  %84 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %3, i32 %71, i32 24)
  %85 = extractvalue %dx.types.ResRet.f32 %84, 0
  %86 = extractvalue %dx.types.ResRet.f32 %84, 1
  %87 = extractvalue %dx.types.ResRet.f32 %84, 2
  %88 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %3, i32 %71, i32 36)
  %89 = extractvalue %dx.types.ResRet.f32 %88, 0
  %90 = extractvalue %dx.types.ResRet.f32 %88, 1
  %91 = extractvalue %dx.types.ResRet.f32 %88, 2
  %94 = uitofp i32 %52 to float
  %95 = uitofp i32 %53 to float
  %96 = uitofp i32 %51 to float
  %dpl.inv51 = fdiv fast float 1.000000e+00, %96
  %97 = fmul fast float %94, %dpl.inv51
  %98 = fmul fast float %95, %dpl.inv51
  %99 = fsub fast float %85, %81
  %100 = fsub fast float %86, %82
  %101 = fsub fast float %87, %83
  %105 = call float @dx.op.tertiary.f32(i32 46, float %98, float %99, float %81)
  %106 = call float @dx.op.tertiary.f32(i32 46, float %98, float %100, float %82)
  %107 = call float @dx.op.tertiary.f32(i32 46, float %98, float %101, float %83)
  %108 = fsub fast float %89, %77
  %109 = fsub fast float %90, %78
  %110 = fsub fast float %91, %79
  %114 = call float @dx.op.tertiary.f32(i32 46, float %98, float %108, float %77)
  %115 = call float @dx.op.tertiary.f32(i32 46, float %98, float %109, float %78)
  %116 = call float @dx.op.tertiary.f32(i32 46, float %98, float %110, float %79)
  %117 = fsub fast float %105, %114
  %118 = fsub fast float %106, %115
  %119 = fsub fast float %107, %116
  %123 = call float @dx.op.tertiary.f32(i32 46, float %117, float %97, float %114)
  %124 = call float @dx.op.tertiary.f32(i32 46, float %118, float %97, float %115)
  %125 = call float @dx.op.tertiary.f32(i32 46, float %119, float %97, float %116)
  %126 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %22, i32 2)
  %127 = extractvalue %dx.types.CBufRet.f32 %126, 0
  %128 = extractvalue %dx.types.CBufRet.f32 %126, 1
  %129 = fadd fast float %127, -2.000000e+00
  %130 = fadd fast float %128, -2.000000e+00
  %131 = extractvalue %dx.types.CBufRet.f32 %126, 2
  %132 = extractvalue %dx.types.CBufRet.f32 %126, 3
  %133 = fmul fast float %129, %131
  %134 = fmul fast float %130, %132
  %1219 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle %22, i32 32)
  %1220 = extractvalue %dx.types.CBufRet.i32 %1219, 0
  %1221 = icmp eq i32 %1220, 0
  %dpl.is_eye = xor i1 %56, true
  %dpl.is_stmode = xor i1 %1221, true
{binoc_ir}  %72 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %3, i32 %71, i32 52)
  %73 = extractvalue %dx.types.ResRet.f32 %72, 0
  %74 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %3, i32 %71, i32 56)
  %75 = extractvalue %dx.types.ResRet.f32 %74, 0
  %92 = call %dx.types.ResRet.i32 @dx.op.bufferLoad.i32(i32 68, %dx.types.Handle %3, i32 %71, i32 48)
  %93 = extractvalue %dx.types.ResRet.i32 %92, 0
  %135 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %21, i32 0)
  %136 = extractvalue %dx.types.CBufRet.f32 %135, 0
  %137 = extractvalue %dx.types.CBufRet.f32 %135, 1
  %138 = extractvalue %dx.types.CBufRet.f32 %135, 2
  %139 = extractvalue %dx.types.CBufRet.f32 %135, 3
  %140 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %21, i32 1)
  %141 = extractvalue %dx.types.CBufRet.f32 %140, 0
  %142 = extractvalue %dx.types.CBufRet.f32 %140, 1
  %143 = extractvalue %dx.types.CBufRet.f32 %140, 2
  %144 = extractvalue %dx.types.CBufRet.f32 %140, 3
  %145 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %21, i32 2)
  %146 = extractvalue %dx.types.CBufRet.f32 %145, 0
  %147 = extractvalue %dx.types.CBufRet.f32 %145, 1
  %148 = extractvalue %dx.types.CBufRet.f32 %145, 2
  %149 = extractvalue %dx.types.CBufRet.f32 %145, 3
  %150 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %21, i32 3)
  %151 = extractvalue %dx.types.CBufRet.f32 %150, 0
  %152 = extractvalue %dx.types.CBufRet.f32 %150, 1
  %153 = extractvalue %dx.types.CBufRet.f32 %150, 2
  %154 = extractvalue %dx.types.CBufRet.f32 %150, 3
  %155 = fmul fast float %123, %136
  %156 = call float @dx.op.tertiary.f32(i32 46, float %124, float %137, float %155)
  %157 = call float @dx.op.tertiary.f32(i32 46, float %125, float %138, float %156)
  %158 = fadd fast float %157, %139
  %159 = fmul fast float %123, %141
  %160 = call float @dx.op.tertiary.f32(i32 46, float %124, float %142, float %159)
  %161 = call float @dx.op.tertiary.f32(i32 46, float %125, float %143, float %160)
  %162 = fadd fast float %161, %144
  %163 = fmul fast float %146, %123
  %164 = call float @dx.op.tertiary.f32(i32 46, float %124, float %147, float %163)
  %165 = call float @dx.op.tertiary.f32(i32 46, float %125, float %148, float %164)
  %166 = fadd fast float %165, %149
  %167 = fmul fast float %151, %123
  %168 = call float @dx.op.tertiary.f32(i32 46, float %124, float %152, float %167)
  %169 = call float @dx.op.tertiary.f32(i32 46, float %125, float %153, float %168)
  %170 = fadd fast float %169, %154
  %171 = fsub fast float -0.000000e+00, %133
  %172 = fsub fast float -0.000000e+00, %134
  %dpl.cz = call float @dx.op.binary.f32(i32 35, float %166, float {_lit(1e-4)})
  %dpl.w = call float @dx.op.binary.f32(i32 35, float %170, float %dpl.cz)
  %dpl.invw = fdiv fast float 1.000000e+00, %dpl.w
  %173 = fmul fast float %158, %dpl.invw
  %174 = fmul fast float %162, %dpl.invw
  %175 = fmul fast float %166, %dpl.invw
  %176 = call float @dx.op.binary.f32(i32 35, float %173, float %171)
  %177 = call float @dx.op.binary.f32(i32 35, float %174, float %172)
  %178 = call float @dx.op.binary.f32(i32 35, float %175, float 0.000000e+00)
  %179 = call float @dx.op.binary.f32(i32 36, float %176, float %133)
  %180 = call float @dx.op.binary.f32(i32 36, float %177, float %134)
  %181 = call float @dx.op.binary.f32(i32 36, float %178, float 1.000000e+00)
  %dpl.ax = call float @dx.op.unary.f32(i32 6, float %158)
  %dpl.ay = call float @dx.op.unary.f32(i32 6, float %162)
  %dpl.mxw = fmul fast float %133, %170
  %dpl.myw = fmul fast float %134, %170
  %dpl.uc0 = fcmp fast oge float %170, {_lit(1e-4)}
  %dpl.uc1 = fcmp fast oge float %166, 0.000000e+00
  %dpl.uc2 = fcmp fast ole float %166, %170
  %dpl.uc3 = fcmp fast ole float %dpl.ax, %dpl.mxw
  %dpl.uc4 = fcmp fast ole float %dpl.ay, %dpl.myw
  %dpl.ua0 = and i1 %dpl.uc0, %dpl.uc1
  %dpl.ua1 = and i1 %dpl.uc2, %dpl.uc3
  %dpl.ua2 = and i1 %dpl.ua0, %dpl.ua1
  %dpl.unclamped = and i1 %dpl.ua2, %dpl.uc4
  br i1 %dpl.unclamped, label %dpl.wpos_done, label %dpl.unproj

dpl.unproj:
  %182 = fmul fast float %179, %dpl.w
  %183 = fmul fast float %180, %dpl.w
  %184 = fmul fast float %181, %dpl.w
  %185 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %21, i32 4)
  %186 = extractvalue %dx.types.CBufRet.f32 %185, 0
  %187 = extractvalue %dx.types.CBufRet.f32 %185, 1
  %188 = extractvalue %dx.types.CBufRet.f32 %185, 2
  %189 = extractvalue %dx.types.CBufRet.f32 %185, 3
  %190 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %21, i32 5)
  %191 = extractvalue %dx.types.CBufRet.f32 %190, 0
  %192 = extractvalue %dx.types.CBufRet.f32 %190, 1
  %193 = extractvalue %dx.types.CBufRet.f32 %190, 2
  %194 = extractvalue %dx.types.CBufRet.f32 %190, 3
  %195 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %21, i32 6)
  %196 = extractvalue %dx.types.CBufRet.f32 %195, 0
  %197 = extractvalue %dx.types.CBufRet.f32 %195, 1
  %198 = extractvalue %dx.types.CBufRet.f32 %195, 2
  %199 = extractvalue %dx.types.CBufRet.f32 %195, 3
  %200 = fmul fast float %186, %182
  %201 = call float @dx.op.tertiary.f32(i32 46, float %183, float %187, float %200)
  %202 = call float @dx.op.tertiary.f32(i32 46, float %184, float %188, float %201)
  %203 = call float @dx.op.tertiary.f32(i32 46, float %dpl.w, float %189, float %202)
  %204 = fmul fast float %191, %182
  %205 = call float @dx.op.tertiary.f32(i32 46, float %183, float %192, float %204)
  %206 = call float @dx.op.tertiary.f32(i32 46, float %184, float %193, float %205)
  %207 = call float @dx.op.tertiary.f32(i32 46, float %dpl.w, float %194, float %206)
  %208 = fmul fast float %196, %182
  %209 = call float @dx.op.tertiary.f32(i32 46, float %183, float %197, float %208)
  %210 = call float @dx.op.tertiary.f32(i32 46, float %184, float %198, float %209)
  %211 = call float @dx.op.tertiary.f32(i32 46, float %dpl.w, float %199, float %210)
  %dpl.r7 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %21, i32 7)
  %dpl.m30 = extractvalue %dx.types.CBufRet.f32 %dpl.r7, 0
  %dpl.m31 = extractvalue %dx.types.CBufRet.f32 %dpl.r7, 1
  %dpl.m32 = extractvalue %dx.types.CBufRet.f32 %dpl.r7, 2
  %dpl.m33 = extractvalue %dx.types.CBufRet.f32 %dpl.r7, 3
  %dpl.w0 = fmul fast float %dpl.m30, %182
  %dpl.w1 = call float @dx.op.tertiary.f32(i32 46, float %183, float %dpl.m31, float %dpl.w0)
  %dpl.w2 = call float @dx.op.tertiary.f32(i32 46, float %184, float %dpl.m32, float %dpl.w1)
  %dpl.w4 = call float @dx.op.tertiary.f32(i32 46, float %dpl.w, float %dpl.m33, float %dpl.w2)
  %dpl.w4s = call float @dx.op.binary.f32(i32 35, float %dpl.w4, float {_lit(1e-6)})
  %dpl.invw4 = fdiv fast float 1.000000e+00, %dpl.w4s
  %dpl.uwx = fmul fast float %203, %dpl.invw4
  %dpl.uwy = fmul fast float %207, %dpl.invw4
  %dpl.uwz = fmul fast float %211, %dpl.invw4
  br label %dpl.wpos_done

dpl.wpos_done:
  %dpl.wx = phi float [ %123, %dpl.binoc_done ], [ %dpl.uwx, %dpl.unproj ]
  %dpl.wy = phi float [ %124, %dpl.binoc_done ], [ %dpl.uwy, %dpl.unproj ]
  %dpl.wz = phi float [ %125, %dpl.binoc_done ], [ %dpl.uwz, %dpl.unproj ]
  %212 = fadd fast float %81, %77
  %213 = fadd fast float %82, %78
  %214 = fadd fast float %83, %79
  %215 = fadd fast float %212, %85
  %216 = fadd fast float %213, %86
  %217 = fadd fast float %214, %87
  %218 = fadd fast float %215, %89
  %219 = fadd fast float %216, %90
  %220 = fadd fast float %217, %91
  %221 = fmul fast float %218, 2.500000e-01
  %222 = fmul fast float %219, 2.500000e-01
  %223 = fmul fast float %220, 2.500000e-01
  %224 = fsub fast float %dpl.wx, %221
  %225 = fsub fast float %dpl.wy, %222
  %226 = fsub fast float %dpl.wz, %223
  %227 = call float @dx.op.dot3.f32(i32 55, float %224, float %225, float %226, float %224, float %225, float %226)
  %228 = call float @dx.op.unary.f32(i32 25, float %227)
  %229 = fmul fast float %228, %224
  %230 = fmul fast float %228, %225
  %231 = fmul fast float %228, %226
  %251 = fmul fast float %179, 5.000000e-01
  %252 = fmul fast float %180, 5.000000e-01
  %253 = fadd fast float %251, 5.000000e-01
  %254 = fsub fast float 5.000000e-01, %252
  %255 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %21, i32 47)
  %256 = extractvalue %dx.types.CBufRet.f32 %255, 0
  %257 = extractvalue %dx.types.CBufRet.f32 %255, 1
  %258 = fmul fast float %256, %253
  %259 = fmul fast float %257, %254
  %260 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %21, i32 36)
  %261 = extractvalue %dx.types.CBufRet.f32 %260, 0
  %262 = extractvalue %dx.types.CBufRet.f32 %260, 1
  %263 = extractvalue %dx.types.CBufRet.f32 %260, 2
  %1068 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %20, i32 0)
  %1069 = extractvalue %dx.types.CBufRet.f32 %1068, 0
  %1070 = extractvalue %dx.types.CBufRet.f32 %1068, 1
  %1071 = extractvalue %dx.types.CBufRet.f32 %1068, 2
  %270 = select i1 %56, float %261, float %1069
  %271 = select i1 %56, float %262, float %1070
  %272 = select i1 %56, float %263, float %1071
"""

    # ---- Pre-sun shared setup + wave-uniform sun early-out (appended at end of %322) ----
    sun_gate = """  %1055 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %20, i32 26)
  %1056 = extractvalue %dx.types.CBufRet.f32 %1055, 0
  %1057 = fmul fast float %1056, %181
  %1058 = extractvalue %dx.types.CBufRet.f32 %1055, 1
  %1059 = fadd fast float %1057, %1058
  %1060 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %20, i32 25)
  %1061 = extractvalue %dx.types.CBufRet.f32 %1060, 0
  %1062 = fmul fast float %1059, %1061
  %1063 = extractvalue %dx.types.CBufRet.f32 %1060, 1
  %1064 = fadd fast float %1062, %1063
  %1065 = call float @dx.op.binary.f32(i32 35, float %1064, float 0x3E7AD7F2A0000000)
  %1066 = fptoui float %258 to i32
  %1067 = fptoui float %259 to i32
  %1072 = fsub fast float %1069, %dpl.wx
  %1073 = fsub fast float %1070, %dpl.wy
  %1074 = fsub fast float %1071, %dpl.wz
  %1075 = call float @dx.op.dot3.f32(i32 55, float %1072, float %1073, float %1074, float %1072, float %1073, float %1074)
  %1076 = call float @dx.op.unary.f32(i32 25, float %1075)
  %1077 = fmul fast float %1072, %1076
  %1078 = fmul fast float %1073, %1076
  %1079 = fmul fast float %1074, %1076
  %dpl.ndv0 = call float @dx.op.dot3.f32(i32 55, float %348, float %350, float %352, float %1077, float %1078, float %1079)
  %dpl.ndv1 = call float @dx.op.binary.f32(i32 35, float %dpl.ndv0, float 0x3EE4F8B580000000)
  %dpl.ndotv = call float @dx.op.binary.f32(i32 36, float %dpl.ndv1, float 1.000000e+00)
  %dpl.wp1 = fadd fast float %73, 1.000000e+00
  %dpl.wp2 = fmul fast float %dpl.wp1, %dpl.wp1
  %dpl.invwrap2 = fdiv fast float 1.000000e+00, %dpl.wp2
  %1080 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %22, i32 6)
  %1081 = extractvalue %dx.types.CBufRet.f32 %1080, 0
  %1082 = extractvalue %dx.types.CBufRet.f32 %1080, 1
  %1083 = extractvalue %dx.types.CBufRet.f32 %1080, 2
  %1084 = call float @dx.op.dot3.f32(i32 55, float %1081, float %1082, float %1083, float %1081, float %1082, float %1083)
  %1085 = fcmp fast ogt float %1084, 0.000000e+00
  %1010 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %18, i32 0)
  %1011 = extractvalue %dx.types.CBufRet.f32 %1010, 2
  %1012 = fmul fast float %1011, 5.000000e+01
  %1013 = call float @dx.op.unary.f32(i32 6, float %1012)
  %1014 = call float @dx.op.unary.f32(i32 7, float %1013)
  %1015 = fadd fast float %1014, 0xBFA99999A0000000
  %1016 = fmul fast float %1015, 0x3FF0D79440000000
  %1017 = call float @dx.op.unary.f32(i32 7, float %1016)
  %1018 = fmul fast float %1017, 2.000000e+00
  %1019 = fsub fast float 3.000000e+00, %1018
  %1020 = fmul fast float %1017, %1017
  %dpl.hfade = fmul fast float %1020, %1019
  %dpl.hfpos = fcmp fast ogt float %dpl.hfade, 0.000000e+00
  %dpl.sun_on = and i1 %1085, %dpl.hfpos
  br i1 %dpl.sun_on, label %dpl.sun_run, label %1203

dpl.sun_run:
"""

    # Between csm_distant_body (%1009) and cloud_body (%1024): apply %dpl.hfade
    sun_hfade_apply = (
        '  %1022 = fmul fast float %dpl.hfade, %1009\n'
        '  %1023 = call float @dx.op.unary.f32(i32 6, float %1022)\n'
    )
    # Between cloud_body (%1054) and sun_brdf_body (%1086): fall straight into %1086
    sun_to_brdf = '  br label %1086\n\n'

    # ---- SECTION B: Cluster lookup (no dead mono calc in stereo) + hoisted loop invariants ----
    section_b = """
; <label>:1203                                    ; preds = %1189, %1086, %322
  %1204 = phi float [ %1180, %1189 ], [ 0.000000e+00, %1086 ], [ 0.000000e+00, %322 ]
  %1205 = phi float [ %1181, %1189 ], [ 0.000000e+00, %1086 ], [ 0.000000e+00, %322 ]
  %1206 = phi float [ %1182, %1189 ], [ 0.000000e+00, %1086 ], [ 0.000000e+00, %322 ]
  %1207 = phi float [ %1200, %1189 ], [ 0.000000e+00, %1086 ], [ 0.000000e+00, %322 ]
  %1208 = phi float [ %1201, %1189 ], [ 0.000000e+00, %1086 ], [ 0.000000e+00, %322 ]
  %1209 = phi float [ %1202, %1189 ], [ 0.000000e+00, %1086 ], [ 0.000000e+00, %322 ]
  %1210 = fdiv fast float -1.562500e-02, %1065
  %1211 = call float @dx.op.unary.f32(i32 21, float %1210)
  %1212 = fsub fast float 1.000000e+00, %1211
  %1213 = fmul fast float %1212, 6.400000e+01
  %1214 = fptoui float %1213 to i32
  %1215 = call i32 @dx.op.binary.i32(i32 40, i32 %1214, i32 63)
  %1216 = lshr i32 %1215, 2
  %1260 = call i32 @dx.op.binary.i32(i32 40, i32 %1216, i32 15)
  %1236 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %22, i32 3)
  %1237 = extractvalue %dx.types.CBufRet.f32 %1236, 0
  %1238 = extractvalue %dx.types.CBufRet.f32 %1236, 1
  %1240 = fadd fast float %1238, 1.270000e+02
  %1242 = fptoui float %1240 to i32
  %1244 = lshr i32 %1242, 7
  %1257 = add nsw i32 %1244, -1
  %1261 = mul i32 %1260, %1244
  br i1 %1221, label %dpl.cl_mono, label %1265

dpl.cl_mono:
  %1217 = lshr i32 %1066, 7
  %1218 = lshr i32 %1067, 7
  %1239 = fadd fast float %1237, 1.270000e+02
  %1241 = fptoui float %1239 to i32
  %1243 = lshr i32 %1241, 7
  %1256 = add nsw i32 %1243, -1
  %1258 = call i32 @dx.op.binary.i32(i32 40, i32 %1217, i32 %1256)
  %1259 = call i32 @dx.op.binary.i32(i32 40, i32 %1218, i32 %1257)
  %1262 = add i32 %1261, %1259
  %1263 = mul i32 %1262, %1243
  %1264 = add i32 %1263, %1258
  br label %1301

; <label>:1265                                    ; preds = %1203
  %1266 = uitofp i32 %1066 to float
  %1268 = icmp eq i32 %55, 2
  %1269 = fadd fast float %1237, %1266
  %1270 = select i1 %1268, float %1269, float %1266
  %1271 = fmul float %1270, 5.000000e-01
  %1272 = fptoui float %1271 to i32
  %1274 = lshr i32 %1067, 7
  %1275 = lshr i32 %1272, 7
  %1276 = fptoui float %1237 to i32
  %1277 = lshr i32 %1276, 1
  %1280 = add nuw i32 %1277, 127
  %1281 = lshr i32 %1280, 7
  %1278 = icmp ult i32 %1272, %1277
  br i1 %1278, label %1285, label %1279

; <label>:1279                                    ; preds = %1265
  %1282 = sub i32 %1272, %1277
  %1283 = lshr i32 %1282, 7
  %1284 = add nuw nsw i32 %1281, %1283
  br label %1285

; <label>:1285                                    ; preds = %1279, %1265
  %1286 = phi i32 [ %1284, %1279 ], [ %1275, %1265 ]
  %1291 = add i32 %1276, 127
  %1292 = sub i32 %1291, %1277
  %1293 = lshr i32 %1292, 7
  %1294 = add nuw nsw i32 %1293, %1281
  %1295 = add nsw i32 %1294, -1
  %1296 = call i32 @dx.op.binary.i32(i32 40, i32 %1286, i32 %1295)
  %1297 = call i32 @dx.op.binary.i32(i32 40, i32 %1274, i32 %1257)
  %1298 = add i32 %1261, %1297
  %1299 = mul i32 %1298, %1294
  %1300 = add i32 %1299, %1296
  br label %1301

; <label>:1301                                    ; preds = %1285, %dpl.cl_mono
  %1302 = phi i32 [ %1300, %1285 ], [ %1264, %dpl.cl_mono ]
  %1303 = shl i32 %1302, 6
  %1304 = call %dx.types.ResRet.i32 @dx.op.bufferLoad.i32(i32 68, %dx.types.Handle %13, i32 %1303, i32 0)
  %1305 = extractvalue %dx.types.ResRet.i32 %1304, 0
  %1306 = call i32 @dx.op.binary.i32(i32 40, i32 %1305, i32 63)
  %1307 = icmp eq i32 %1306, 0
  br i1 %1307, label %2034, label %1308

; <label>:1308                                    ; preds = %1301
  %dpl.c5 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %18, i32 5)
  %dpl.max_att = extractvalue %dx.types.CBufRet.f32 %dpl.c5, 2
  %dpl.cl_base = or i32 %1303, 1
  br label %1309
"""

    # ---- SECTION C: Lazy-loaded local light loop ----
    section_c = f"""
; <label>:1309                                    ; preds = %1365, %1308
  %1310 = phi float [ %1366, %1365 ], [ %1204, %1308 ]
  %1311 = phi float [ %1367, %1365 ], [ %1205, %1308 ]
  %1312 = phi float [ %1368, %1365 ], [ %1206, %1308 ]
  %1313 = phi float [ %1369, %1365 ], [ %1207, %1308 ]
  %1314 = phi float [ %1370, %1365 ], [ %1208, %1308 ]
  %1315 = phi float [ %1371, %1365 ], [ %1209, %1308 ]
  %1316 = phi i32 [ %1317, %1365 ], [ %1306, %1308 ]
  %1317 = add i32 %1316, -1
  %1319 = add i32 %1317, %dpl.cl_base
  %1320 = call %dx.types.ResRet.i32 @dx.op.bufferLoad.i32(i32 68, %dx.types.Handle %13, i32 %1319, i32 0)
  %1321 = extractvalue %dx.types.ResRet.i32 %1320, 0
  ; Lazy load #1: flags1 (offset 44) only -> reject non-particle lights immediately.
  %1335 = call %dx.types.ResRet.i32 @dx.op.bufferLoad.i32(i32 68, %dx.types.Handle %12, i32 %1321, i32 44)
  %1336 = extractvalue %dx.types.ResRet.i32 %1335, 0
  %1363 = and i32 %1336, 1024
  %1364 = icmp eq i32 %1363, 0
  br i1 %1364, label %1365, label %1373, !dx.controlflow.hints !57

; <label>:1365                                    ; preds = %2007, %1658, %1448, %1416, %dpl.l_nonarea, %1309
  %1366 = phi float [ %2027, %2007 ], [ %1310, %1658 ], [ %1310, %1448 ], [ %1310, %1416 ], [ %1310, %dpl.l_nonarea ], [ %1310, %1309 ]
  %1367 = phi float [ %2028, %2007 ], [ %1311, %1658 ], [ %1311, %1448 ], [ %1311, %1416 ], [ %1311, %dpl.l_nonarea ], [ %1311, %1309 ]
  %1368 = phi float [ %2029, %2007 ], [ %1312, %1658 ], [ %1312, %1448 ], [ %1312, %1416 ], [ %1312, %dpl.l_nonarea ], [ %1312, %1309 ]
  %1369 = phi float [ %2030, %2007 ], [ %1313, %1658 ], [ %1313, %1448 ], [ %1313, %1416 ], [ %1313, %dpl.l_nonarea ], [ %1313, %1309 ]
  %1370 = phi float [ %2031, %2007 ], [ %1314, %1658 ], [ %1314, %1448 ], [ %1314, %1416 ], [ %1314, %dpl.l_nonarea ], [ %1314, %1309 ]
  %1371 = phi float [ %2032, %2007 ], [ %1315, %1658 ], [ %1315, %1448 ], [ %1315, %1416 ], [ %1315, %dpl.l_nonarea ], [ %1315, %1309 ]
  %1372 = icmp eq i32 %1317, 0
  br i1 %1372, label %2033, label %1309

; <label>:1373                                    ; preds = %1309
  ; Lazy load #2: pos (0) + invRadius (68) only.
  %1322 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %12, i32 %1321, i32 0)
  %1376 = extractvalue %dx.types.ResRet.f32 %1322, 0
  %1375 = extractvalue %dx.types.ResRet.f32 %1322, 1
  %1374 = extractvalue %dx.types.ResRet.f32 %1322, 2
  %1343 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %12, i32 %1321, i32 68)
  %1344 = extractvalue %dx.types.ResRet.f32 %1343, 0
  %1377 = fsub fast float %1376, %dpl.wx
  %1378 = fsub fast float %1375, %dpl.wy
  %1379 = fsub fast float %1374, %dpl.wz
  %1391 = call float @dx.op.dot3.f32(i32 55, float %1377, float %1378, float %1379, float %1377, float %1378, float %1379)
  %1423 = fmul fast float %1344, %1344
  %1382 = and i32 %1336, 8192
  %1383 = icmp ne i32 %1382, 0
  br i1 %1383, label %dpl.l_areachk, label %dpl.l_nonarea

dpl.l_nonarea:
  ; Non-area fast range reject: if invRadius > 0 && dist2 * invRadius^2 >= 1.00001 -> atten == 0.
  %dpl.d2r2 = fmul fast float %1423, %1391
  %dpl.irpos = fcmp fast ogt float %1344, 0.000000e+00
  %dpl.outrng = fcmp fast oge float %dpl.d2r2, {_lit(1.00001)}
  %dpl.rej = and i1 %dpl.irpos, %dpl.outrng
  br i1 %dpl.rej, label %1365, label %1416

dpl.l_areachk:
  %dpl.a48 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %12, i32 %1321, i32 48)
  %dpl.a48_1 = extractvalue %dx.types.ResRet.f32 %dpl.a48, 1
  %dpl.a48_2 = extractvalue %dx.types.ResRet.f32 %dpl.a48, 2
  %1384 = fcmp fast oge float %dpl.a48_1, 0.000000e+00
  br i1 %1384, label %1392, label %1416

; <label>:1392                                    ; preds = %dpl.l_areachk
  %dpl.a96 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %12, i32 %1321, i32 96)
  %dpl.a96_0 = extractvalue %dx.types.ResRet.f32 %dpl.a96, 0
  %dpl.a96_1 = extractvalue %dx.types.ResRet.f32 %dpl.a96, 1
  %dpl.a96_2 = extractvalue %dx.types.ResRet.f32 %dpl.a96, 2
  %1393 = fsub fast float %1377, %dpl.a96_0
  %1394 = fsub fast float %1378, %dpl.a96_1
  %1395 = fsub fast float %1379, %dpl.a96_2
  %1396 = fadd fast float %dpl.a96_0, %1377
  %1397 = fadd fast float %dpl.a96_1, %1378
  %1398 = fadd fast float %dpl.a96_2, %1379
  %1399 = call float @dx.op.dot3.f32(i32 55, float %1393, float %1394, float %1395, float %1393, float %1394, float %1395)
  %1400 = call float @dx.op.dot3.f32(i32 55, float %1396, float %1397, float %1398, float %1396, float %1397, float %1398)
  %1401 = fmul fast float %1400, %1399
  ; Hardware Rsqrt replaces 10-inst Quake III bitcast approximation.
  %1410 = call float @dx.op.unary.f32(i32 25, float %1401)
  %1411 = call float @dx.op.dot3.f32(i32 55, float %1393, float %1394, float %1395, float %1396, float %1397, float %1398)
  %1412 = fmul fast float %1411, 5.000000e-01
  %1413 = fmul fast float %1412, %1410
  %1414 = fadd fast float %1413, 5.000000e-01
  %1415 = fdiv fast float %1414, %1410
  br label %1416

; <label>:1416                                    ; preds = %1392, %dpl.l_areachk, %dpl.l_nonarea
  %1417 = phi float [ %1415, %1392 ], [ %1391, %dpl.l_areachk ], [ %1391, %dpl.l_nonarea ]
  %1385 = phi i1 [ true, %1392 ], [ false, %dpl.l_areachk ], [ false, %dpl.l_nonarea ]
  %dpl.p48_1 = phi float [ %dpl.a48_1, %1392 ], [ 0.000000e+00, %dpl.l_areachk ], [ 0.000000e+00, %dpl.l_nonarea ]
  %dpl.p48_2 = phi float [ %dpl.a48_2, %1392 ], [ 0.000000e+00, %dpl.l_areachk ], [ 0.000000e+00, %dpl.l_nonarea ]
  %dpl.p96_0 = phi float [ %dpl.a96_0, %1392 ], [ 0.000000e+00, %dpl.l_areachk ], [ 0.000000e+00, %dpl.l_nonarea ]
  %dpl.p96_1 = phi float [ %dpl.a96_1, %1392 ], [ 0.000000e+00, %dpl.l_areachk ], [ 0.000000e+00, %dpl.l_nonarea ]
  %dpl.p96_2 = phi float [ %dpl.a96_2, %1392 ], [ 0.000000e+00, %dpl.l_areachk ], [ 0.000000e+00, %dpl.l_nonarea ]
  ; Lazy load #3: packed (28) + color (32). Skip light if neither diffuse nor specular is enabled.
  %1329 = call %dx.types.ResRet.i32 @dx.op.bufferLoad.i32(i32 68, %dx.types.Handle %12, i32 %1321, i32 28)
  %1330 = extractvalue %dx.types.ResRet.i32 %1329, 0
  %2014 = and i32 %1336, 2048
  %2015 = icmp ne i32 %2014, 0
  %2020 = lshr i32 %1330, 8
  %2021 = and i32 %2020, 255
  %dpl.hspec = icmp ne i32 %2021, 0
  %dpl.hany = or i1 %2015, %dpl.hspec
  br i1 %dpl.hany, label %dpl.l_atten, label %1365

dpl.l_atten:
  %1331 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %12, i32 %1321, i32 32)
  %1332 = extractvalue %dx.types.ResRet.f32 %1331, 0
  %1333 = extractvalue %dx.types.ResRet.f32 %1331, 1
  %1334 = extractvalue %dx.types.ResRet.f32 %1331, 2
  %1418 = call float @dx.op.unary.f32(i32 24, float %1417)
  %1419 = fmul fast float %1418, %1344
  %1420 = call float @dx.op.unary.f32(i32 7, float %1419)
  %1421 = and i32 %1336, 256
  %1422 = icmp ne i32 %1421, 0
  %1424 = fmul fast float %1423, %1417
  %1425 = fmul fast float %1424, %1424
  %1426 = call float @dx.op.unary.f32(i32 7, float %1425)
  %1427 = fsub fast float 1.000000e+00, %1426
  %1428 = fmul fast float %1427, %1427
  %1429 = call float @dx.op.binary.f32(i32 35, float %1417, float {_lit(1e-4)})
  %1430 = fdiv fast float %1428, %1429
  %1431 = fsub fast float 1.000000e+00, %1420
  %1432 = select i1 %1422, float %1430, float %1431
  %1433 = and i32 %1336, 512
  %1434 = icmp ne i32 %1433, 0
  %1437 = call float @dx.op.binary.f32(i32 36, float %1432, float %dpl.max_att)
  %1438 = select i1 %1434, float %1437, float %1432
  %1439 = fadd fast float %1332, %1333
  %1440 = fadd fast float %1439, %1334
  %1441 = fdiv fast float 0x3F847AE140000000, %1440
  %1442 = fmul fast float %1441, 2.000000e+00
  %1443 = fcmp fast olt float %1438, %1442
  br i1 %1443, label %1444, label %1448

; <label>:1444                                    ; preds = %dpl.l_atten
  %1445 = fsub fast float %1438, %1441
  %1446 = call float @dx.op.unary.f32(i32 7, float %1445)
  %1447 = fmul fast float %1446, 2.000000e+00
  br label %1448

; <label>:1448                                    ; preds = %1444, %dpl.l_atten
  %1449 = phi float [ %1447, %1444 ], [ %1438, %dpl.l_atten ]
  %1450 = fcmp fast ogt float %1449, 0.000000e+00
  br i1 %1450, label %1451, label %1365, !dx.controlflow.hints !58

; <label>:1451                                    ; preds = %1448
  ; Lazy load #4: iesProfile (72) + conditional direction (16) only when spot/areaSpot/IES/shadow/dirOverride.
  %1380 = and i32 %1336, 1
  %1381 = icmp ne i32 %1380, 0
  %1386 = and i32 %1336, 4
  %1389 = icmp eq i32 %1386, 0
  %1390 = and i1 %1389, %1385
  %1387 = and i32 %1336, 32768
  %1388 = icmp ne i32 %1387, 0
  %1661 = and i32 %1336, 128
  %1662 = icmp ne i32 %1661, 0
  %1345 = call %dx.types.ResRet.i32 @dx.op.bufferLoad.i32(i32 68, %dx.types.Handle %12, i32 %1321, i32 72)
  %1346 = extractvalue %dx.types.ResRet.i32 %1345, 0
  %1529 = and i32 %1346, 255
  %1532 = icmp eq i32 %1529, 0
  %dpl.hies = xor i1 %1532, true
  %dpl.nd0 = or i1 %1381, %1390
  %dpl.nd1 = or i1 %dpl.hies, %1388
  %dpl.nd2 = or i1 %dpl.nd0, %dpl.nd1
  %dpl.ndir = or i1 %dpl.nd2, %1662
  br i1 %dpl.ndir, label %dpl.load_dir, label %dpl.dir_done

dpl.load_dir:
  %1325 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %12, i32 %1321, i32 16)
  %dpl.dx = extractvalue %dx.types.ResRet.f32 %1325, 0
  %dpl.dy = extractvalue %dx.types.ResRet.f32 %1325, 1
  %dpl.dz = extractvalue %dx.types.ResRet.f32 %1325, 2
  br label %dpl.dir_done

dpl.dir_done:
  %1326 = phi float [ %dpl.dx, %dpl.load_dir ], [ 0.000000e+00, %1451 ]
  %1327 = phi float [ %dpl.dy, %dpl.load_dir ], [ 0.000000e+00, %1451 ]
  %1328 = phi float [ %dpl.dz, %dpl.load_dir ], [ 0.000000e+00, %1451 ]
  ; Only compute L/dist and -dot(L_norm, dir) when spot or (IES && !areaSpot).
  %dpl.narea_sp = xor i1 %1390, true
  %dpl.ies_cos = and i1 %dpl.hies, %dpl.narea_sp
  %dpl.need_cos = or i1 %1381, %dpl.ies_cos
  br i1 %dpl.need_cos, label %dpl.calc_cos, label %dpl.cos_done

dpl.calc_cos:
  %dpl.inv1418 = fdiv fast float 1.000000e+00, %1418
  %1452 = fmul fast float %1377, %dpl.inv1418
  %1453 = fmul fast float %1378, %dpl.inv1418
  %1454 = fmul fast float %1379, %dpl.inv1418
  %1455 = call float @dx.op.dot3.f32(i32 55, float %1452, float %1453, float %1454, float %1326, float %1327, float %1328)
  %dpl.cosv = fsub fast float -0.000000e+00, %1455
  br label %dpl.cos_done

dpl.cos_done:
  %1456 = phi float [ %dpl.cosv, %dpl.calc_cos ], [ 0.000000e+00, %dpl.dir_done ]
  br i1 %1381, label %1457, label %1465

; <label>:1457                                    ; preds = %dpl.cos_done
  %dpl.s48 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %12, i32 %1321, i32 48)
  %dpl.s48_0 = extractvalue %dx.types.ResRet.f32 %dpl.s48, 0
  %dpl.s48_1 = extractvalue %dx.types.ResRet.f32 %dpl.s48, 1
  %dpl.s48_2 = extractvalue %dx.types.ResRet.f32 %dpl.s48, 2
  %1458 = fmul fast float %dpl.s48_0, %1456
  %1459 = fadd fast float %1458, %dpl.s48_1
  %1460 = call float @dx.op.unary.f32(i32 7, float %1459)
  %1461 = call float @dx.op.unary.f32(i32 6, float %1460)
  %1462 = call float @dx.op.unary.f32(i32 23, float %1461)
  %1463 = fmul fast float %1462, %dpl.s48_2
  %1464 = call float @dx.op.unary.f32(i32 21, float %1463)
  br label %1526

; <label>:1465                                    ; preds = %dpl.cos_done
  br i1 %1390, label %1466, label %1526

; <label>:1466                                    ; preds = %1465
  %1349 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %12, i32 %1321, i32 80)
  %1350 = extractvalue %dx.types.ResRet.f32 %1349, 0
  %1351 = extractvalue %dx.types.ResRet.f32 %1349, 1
  %1352 = extractvalue %dx.types.ResRet.f32 %1349, 2
  %1467 = fmul fast float %1328, 2.000000e+00
  %1468 = fmul fast float %1327, -2.000000e+00
  %1469 = fmul fast float %dpl.p48_2, %1467
  %1470 = fmul fast float %dpl.p48_2, %1468
  %1471 = fmul fast float %1468, %1327
  %1472 = fmul fast float %1467, %1328
  %1473 = fmul fast float %1468, %1326
  %1474 = fmul fast float %1467, %1326
  %1475 = fsub fast float 1.000000e+00, %1472
  %1476 = fadd fast float %1475, %1471
  %1477 = fsub fast float %1469, %1473
  %1478 = fadd fast float %1470, %1474
  %1479 = fmul fast float %1328, -2.000000e+00
  %1480 = fmul fast float %1326, 2.000000e+00
  %1481 = fmul fast float %dpl.p48_2, %1479
  %1482 = fmul fast float %dpl.p48_2, %1480
  %1483 = fmul fast float %1480, %1327
  %1484 = fmul fast float %1479, %1328
  %1485 = fmul fast float %1480, %1326
  %1486 = fmul fast float %1479, %1327
  %1487 = fadd fast float %1481, %1483
  %1488 = fsub fast float 1.000000e+00, %1485
  %1489 = fadd fast float %1488, %1484
  %1490 = fsub fast float %1482, %1486
  %1491 = fsub fast float %1376, %dpl.p96_0
  %1492 = fsub fast float %1375, %dpl.p96_1
  %1493 = fsub fast float %1374, %dpl.p96_2
  %1494 = fsub fast float %dpl.wx, %1491
  %1495 = fsub fast float %dpl.wy, %1492
  %1496 = fsub fast float %dpl.wz, %1493
  %1497 = call float @dx.op.dot3.f32(i32 55, float %1494, float %1495, float %1496, float %1476, float %1477, float %1478)
  %1498 = fdiv fast float %1497, %dpl.p48_1
  %1499 = call float @dx.op.unary.f32(i32 7, float %1498)
  %1500 = fmul fast float %dpl.p96_0, 2.000000e+00
  %1501 = fmul fast float %dpl.p96_1, 2.000000e+00
  %1502 = fmul fast float %dpl.p96_2, 2.000000e+00
  %1503 = fmul fast float %1500, %1499
  %1504 = fmul fast float %1501, %1499
  %1505 = fmul fast float %1502, %1499
  %1506 = fsub fast float %1491, %dpl.wx
  %1507 = fadd fast float %1506, %1503
  %1508 = fsub fast float %1492, %dpl.wy
  %1509 = fadd fast float %1508, %1504
  %1510 = fsub fast float %1493, %dpl.wz
  %1511 = fadd fast float %1510, %1505
  %1512 = call float @dx.op.dot3.f32(i32 55, float %1507, float %1509, float %1511, float %1507, float %1509, float %1511)
  %1513 = call float @dx.op.unary.f32(i32 25, float %1512)
  %1514 = fmul fast float %1507, %1513
  %1515 = fmul fast float %1509, %1513
  %1516 = fmul fast float %1511, %1513
  %1517 = call float @dx.op.dot3.f32(i32 55, float %1514, float %1515, float %1516, float %1487, float %1489, float %1490)
  %1518 = fsub fast float -0.000000e+00, %1517
  %1519 = fmul fast float %1350, %1518
  %1520 = fadd fast float %1519, %1351
  %1521 = call float @dx.op.unary.f32(i32 7, float %1520)
  %1522 = call float @dx.op.unary.f32(i32 6, float %1521)
  %1523 = call float @dx.op.unary.f32(i32 23, float %1522)
  %1524 = fmul fast float %1523, %1352
  %1525 = call float @dx.op.unary.f32(i32 21, float %1524)
  br label %1526

; <label>:1526                                    ; preds = %1466, %1465, %1457
  %1527 = phi float [ %1464, %1457 ], [ %1525, %1466 ], [ 1.000000e+00, %1465 ]
  %1528 = phi float [ %1456, %1457 ], [ %1518, %1466 ], [ %1456, %1465 ]
  br i1 %1532, label %1541, label %1533, !dx.controlflow.hints !59

; <label>:1533                                    ; preds = %1526
  %1534 = fmul fast float %1528, %1528
  %1535 = uitofp i32 %1529 to float
  %1536 = fmul fast float %1535, 3.906250e-03
  %1537 = fadd fast float %1536, 1.953125e-03
  %1538 = call %dx.types.ResRet.f32 @dx.op.sampleLevel.f32(i32 62, %dx.types.Handle %6, %dx.types.Handle %14, float %1534, float %1537, float undef, float undef, i32 0, i32 0, i32 undef, float 0.000000e+00)
  %1539 = extractvalue %dx.types.ResRet.f32 %1538, 0
  %1540 = fmul fast float %1539, %1527
  br label %1541

; <label>:1541                                    ; preds = %1533, %1526
  %1542 = phi float [ %1540, %1533 ], [ %1527, %1526 ]
  %1543 = fmul fast float %1542, %1449
  %1544 = fcmp fast ogt float %1543, 0.000000e+00
  %1545 = and i1 %1388, %1544
  br i1 %1545, label %1546, label %1658, !dx.controlflow.hints !60

; <label>:1546                                    ; preds = %1541
  ; Lazy load #5: shadow fields (12, 64, 76, 92, 112, 124) ONLY for shadowed lights with atten > 0.
  %1341 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %12, i32 %1321, i32 64)
  %1342 = extractvalue %dx.types.ResRet.f32 %1341, 0
  %1547 = xor i1 %1390, true
  %1548 = or i1 %1381, %1547
  %1549 = select i1 %1381, float %1326, float 0.000000e+00
  %1550 = select i1 %1381, float %1327, float 0.000000e+00
  %1551 = select i1 %1381, float %1328, float 0.000000e+00
  br i1 %1548, label %1565, label %1552

; <label>:1552                                    ; preds = %1546
  %1553 = fmul fast float %1328, -2.000000e+00
  %1554 = fmul fast float %1326, 2.000000e+00
  %1555 = fmul fast float %dpl.p48_2, %1553
  %1556 = fmul fast float %dpl.p48_2, %1554
  %1557 = fmul fast float %1554, %1327
  %1558 = fmul fast float %1553, %1328
  %1559 = fmul fast float %1554, %1326
  %1560 = fmul fast float %1553, %1327
  %1561 = fadd fast float %1555, %1557
  %1562 = fsub fast float 1.000000e+00, %1559
  %1563 = fadd fast float %1562, %1558
  %1564 = fsub fast float %1556, %1560
  br label %1565

; <label>:1565                                    ; preds = %1552, %1546
  %1566 = phi float [ %1561, %1552 ], [ %1549, %1546 ]
  %1567 = phi float [ %1563, %1552 ], [ %1550, %1546 ]
  %1568 = phi float [ %1564, %1552 ], [ %1551, %1546 ]
  br i1 %1390, label %1569, label %1583

; <label>:1569                                    ; preds = %1565
  %1323 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %12, i32 %1321, i32 12)
  %1324 = extractvalue %dx.types.ResRet.f32 %1323, 0
  %1570 = fmul fast float %dpl.p48_1, 5.000000e-01
  %1571 = fmul fast float %1570, %1342
  %1572 = fmul fast float %1566, %1571
  %1573 = fmul fast float %1567, %1571
  %1574 = fmul fast float %1568, %1571
  %1575 = fsub fast float %1377, %1572
  %1576 = fsub fast float %1378, %1573
  %1577 = fsub fast float %1379, %1574
  %1578 = call float @dx.op.dot3.f32(i32 55, float %1575, float %1576, float %1577, float %1575, float %1576, float %1577)
  %1579 = call float @dx.op.unary.f32(i32 24, float %1578)
  %1580 = fadd fast float %1571, %1324
  %1581 = fdiv fast float %1579, %1580
  %1582 = call float @dx.op.unary.f32(i32 7, float %1581)
  br label %1583

; <label>:1583                                    ; preds = %1569, %1565
  %1584 = phi float [ %1582, %1569 ], [ %1420, %1565 ]
  %1585 = phi float [ %1572, %1569 ], [ -0.000000e+00, %1565 ]
  %1586 = phi float [ %1573, %1569 ], [ -0.000000e+00, %1565 ]
  %1587 = phi float [ %1574, %1569 ], [ -0.000000e+00, %1565 ]
  %1347 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %12, i32 %1321, i32 76)
  %1348 = extractvalue %dx.types.ResRet.f32 %1347, 0
  %1353 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %12, i32 %1321, i32 92)
  %1354 = extractvalue %dx.types.ResRet.f32 %1353, 0
  %1359 = call %dx.types.ResRet.i32 @dx.op.bufferLoad.i32(i32 68, %dx.types.Handle %12, i32 %1321, i32 112)
  %1360 = extractvalue %dx.types.ResRet.i32 %1359, 0
  %1361 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %12, i32 %1321, i32 124)
  %1362 = extractvalue %dx.types.ResRet.f32 %1361, 0
  %1588 = fsub float %1587, %1379
  %1589 = fsub float %1586, %1378
  %1590 = fsub float %1585, %1377
  %1591 = fmul fast float %1567, %1362
  %1592 = fmul fast float %1568, %1354
  %1593 = fsub fast float %1591, %1592
  %1594 = fmul fast float %1568, %1348
  %1595 = fmul fast float %1566, %1362
  %1596 = fsub fast float %1594, %1595
  %1597 = fmul fast float %1566, %1354
  %1598 = fmul fast float %1567, %1348
  %1599 = fsub fast float %1597, %1598
  %1600 = fmul fast float %1590, %1593
  %1601 = call float @dx.op.tertiary.f32(i32 46, float %1596, float %1589, float %1600)
  %1602 = call float @dx.op.tertiary.f32(i32 46, float %1599, float %1588, float %1601)
  %1603 = fmul fast float %1590, %1348
  %1604 = call float @dx.op.tertiary.f32(i32 46, float %1354, float %1589, float %1603)
  %1605 = call float @dx.op.tertiary.f32(i32 46, float %1362, float %1588, float %1604)
  %1606 = fmul fast float %1590, %1566
  %1607 = call float @dx.op.tertiary.f32(i32 46, float %1567, float %1589, float %1606)
  %1608 = call float @dx.op.tertiary.f32(i32 46, float %1568, float %1588, float %1607)
  %1610 = fmul fast float %1602, %1342
  %1611 = fmul fast float %1342, %1605
  %dpl.inv1608 = fdiv fast float 1.000000e+00, %1608
  %1612 = fmul fast float %1610, %dpl.inv1608
  %1613 = fmul fast float %1611, %dpl.inv1608
  %1614 = fmul fast float %1612, 5.000000e-01
  %1615 = fmul fast float %1613, 5.000000e-01
  %1616 = fadd fast float %1614, 5.000000e-01
  %1617 = fsub fast float 5.000000e-01, %1615
  %1623 = fadd fast float %1616, -5.000000e-01
  %1624 = fadd fast float %1617, -5.000000e-01
  %1625 = call float @dx.op.unary.f32(i32 6, float %1623)
  %1626 = call float @dx.op.unary.f32(i32 6, float %1624)
  %1627 = fcmp fast olt float %1625, 5.000000e-01
  %1628 = fcmp fast olt float %1626, 5.000000e-01
  %1629 = and i1 %1627, %1628
  br i1 %1629, label %1631, label %1658, !dx.controlflow.hints !61

; <label>:1631                                    ; preds = %1583
  %1633 = lshr i32 %1360, 16
  %1634 = uitofp i32 %1633 to float
  %1635 = call float @dx.op.unary.f32(i32 7, float %1616)
  %1636 = call float @dx.op.unary.f32(i32 7, float %1617)
  %1637 = call %dx.types.ResRet.f32 @dx.op.sampleLevel.f32(i32 62, %dx.types.Handle %9, %dx.types.Handle %15, float %1635, float %1636, float %1634, float undef, i32 0, i32 0, i32 undef, float 0.000000e+00)
  %1638 = extractvalue %dx.types.ResRet.f32 %1637, 0
  %1639 = extractvalue %dx.types.ResRet.f32 %1637, 1
  %1640 = fmul fast float %1638, %1638
  %1641 = fsub fast float %1638, %1584
  %1642 = fmul fast float %1641, %1641
  %1643 = fsub fast float %1639, %1640
  %1644 = call float @dx.op.binary.f32(i32 35, float %1643, float 0x3EE4F8B580000000)
  %1645 = fadd fast float %1642, %1644
  %1646 = fdiv fast float %1644, %1645
  %1647 = fcmp fast ogt float %1584, %1638
  %1648 = fadd fast float %1646, 0xBFA47AE140000000
  %1649 = fmul fast float %1648, 0x3FF0AAAAC0000000
  %1650 = call float @dx.op.unary.f32(i32 7, float %1649)
  %1651 = and i32 %1330, 255
  %1652 = uitofp i32 %1651 to float
  %1653 = fmul fast float %1652, 0x3F70101020000000
  %1654 = fadd fast float %1650, -1.000000e+00
  %1655 = select i1 %1647, float %1654, float 0.000000e+00
  %1656 = fmul fast float %1653, %1655
  %1657 = fadd fast float %1656, 1.000000e+00
  br label %1658

; <label>:1658                                    ; preds = %1631, %1583, %1541
  %1659 = phi float [ %1657, %1631 ], [ 1.000000e+00, %1583 ], [ 1.000000e+00, %1541 ]
  %1669 = fmul fast float %1543, %1659
  %1670 = fcmp fast ogt float %1669, 0.000000e+00
  br i1 %1670, label %1671, label %1365, !dx.controlflow.hints !62

; <label>:1671                                    ; preds = %1658
  %1663 = fsub fast float -0.000000e+00, %1326
  %1664 = fsub fast float -0.000000e+00, %1327
  %1665 = fsub fast float -0.000000e+00, %1328
  %1666 = select i1 %1662, float %1663, float %1377
  %1667 = select i1 %1662, float %1664, float %1378
  %1668 = select i1 %1662, float %1665, float %1379
  %dpl.ddir = call float @dx.op.dot3.f32(i32 55, float %1666, float %1667, float %1668, float %1666, float %1667, float %1668)
  %1672 = select i1 %1662, float %dpl.ddir, float %1391
  ; Hardware Rsqrt replaces 10-inst Quake III bitcast approximation.
  %1681 = call float @dx.op.unary.f32(i32 25, float %1672)
  %1682 = fmul fast float %1681, %1666
  %1683 = fmul fast float %1681, %1667
  %1684 = fmul fast float %1681, %1668
  %1690 = fmul fast float %1669, %1332
  %1691 = fmul fast float %1669, %1333
  %1692 = fmul fast float %1669, %1334
  %1693 = and i32 %1336, 2
  %1694 = icmp eq i32 %1693, 0
  br i1 %1694, label %1937, label %1696, !dx.controlflow.hints !63

; <label>:1696                                    ; preds = %1671
  %dpl.b48 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %12, i32 %1321, i32 48)
  %1338 = extractvalue %dx.types.ResRet.f32 %dpl.b48, 0
  %1339 = extractvalue %dx.types.ResRet.f32 %dpl.b48, 1
  %dpl.b96 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %12, i32 %1321, i32 96)
  %1356 = extractvalue %dx.types.ResRet.f32 %dpl.b96, 0
  %1357 = extractvalue %dx.types.ResRet.f32 %dpl.b96, 1
  %1358 = extractvalue %dx.types.ResRet.f32 %dpl.b96, 2
  %1685 = lshr i32 %1336, 24
  %1686 = uitofp i32 %1685 to float
  %1687 = fmul fast float %1686, 0x3F80204080000000
  %1688 = call float @dx.op.binary.f32(i32 35, float %1687, float 0x3FA47AE140000000)
  %1689 = call float @dx.op.binary.f32(i32 36, float %1688, float 1.000000e+00)
  %1695 = fmul fast float %1689, %1689
  %1697 = fsub fast float -0.000000e+00, %1077
  %1698 = fsub fast float -0.000000e+00, %1078
  %1699 = fsub fast float -0.000000e+00, %1079
  %1700 = call float @dx.op.dot3.f32(i32 55, float %1697, float %1698, float %1699, float %348, float %350, float %352)
  %1701 = fmul fast float %1700, 2.000000e+00
  %1702 = fmul fast float %1701, %348
  %1703 = fmul fast float %1701, %350
  %1704 = fmul fast float %1701, %352
  %1705 = fsub fast float %1666, %1356
  %1706 = fsub fast float %1667, %1357
  %1707 = fsub fast float %1668, %1358
  %1708 = call float @dx.op.binary.f32(i32 35, float %1338, float 0x3F847AE140000000)
  %1709 = fsub fast float 1.000000e+00, %1695
  %1710 = call float @dx.op.unary.f32(i32 24, float %1709)
  %1711 = fadd fast float %1710, %1695
  %1712 = fmul fast float %1711, %1709
  %1713 = fsub fast float %349, %1077
  %1714 = fsub fast float %1713, %1702
  %1715 = fsub fast float %351, %1078
  %1716 = fsub fast float %1715, %1703
  %1717 = fsub fast float %353, %1079
  %1718 = fsub fast float %1717, %1704
  %1719 = fmul fast float %1712, %1714
  %1720 = fmul fast float %1712, %1716
  %1721 = fmul fast float %1712, %1718
  %1722 = fadd fast float %1719, %348
  %1723 = fadd fast float %1720, %350
  %1724 = fadd fast float %1721, %352
  %1725 = call float @dx.op.dot3.f32(i32 55, float %1722, float %1723, float %1724, float %1722, float %1723, float %1724)
  %1726 = call float @dx.op.unary.f32(i32 25, float %1725)
  %1727 = fmul fast float %1722, %1726
  %1728 = fmul fast float %1723, %1726
  %1729 = fmul fast float %1724, %1726
  %1730 = fcmp fast ogt float %1339, 0.000000e+00
  br i1 %1730, label %1731, label %1767, !dx.controlflow.hints !64

; <label>:1731                                    ; preds = %1696
  %1733 = fmul fast float %1681, %1339
  %1735 = fadd fast float %1689, %1733
  %1736 = fdiv fast float %1689, %1735
  %1737 = fmul fast float %1356, 2.000000e+00
  %1738 = fmul fast float %1357, 2.000000e+00
  %1739 = fmul fast float %1358, 2.000000e+00
  %1740 = fmul fast float %1339, %1339
  %1741 = call float @dx.op.dot3.f32(i32 55, float %1727, float %1728, float %1729, float %1737, float %1738, float %1739)
  %1742 = fmul fast float %1741, %1727
  %1743 = fmul fast float %1741, %1728
  %1744 = fmul fast float %1741, %1729
  %1745 = fsub fast float %1742, %1737
  %1746 = fsub fast float %1743, %1738
  %1747 = fsub fast float %1744, %1739
  %1748 = call float @dx.op.dot3.f32(i32 55, float %1705, float %1706, float %1707, float %1745, float %1746, float %1747)
  %1749 = fmul fast float %1741, %1741
  %1750 = fsub fast float %1740, %1749
  %1751 = fdiv fast float %1748, %1750
  %1752 = call float @dx.op.unary.f32(i32 7, float %1751)
  %1753 = fmul fast float %1752, %1737
  %1754 = fmul fast float %1752, %1738
  %1755 = fmul fast float %1752, %1739
  %1756 = fadd fast float %1753, %1705
  %1757 = fadd fast float %1754, %1706
  %1758 = fadd fast float %1755, %1707
  %1759 = call float @dx.op.dot3.f32(i32 55, float %1756, float %1757, float %1758, float %1756, float %1757, float %1758)
  %1760 = call float @dx.op.unary.f32(i32 25, float %1759)
  %1761 = fmul fast float %1756, %1760
  %1762 = fmul fast float %1757, %1760
  %1763 = fmul fast float %1758, %1760
  %1764 = call float @dx.op.dot3.f32(i32 55, float %348, float %350, float %352, float %1761, float %1762, float %1763)
  %1765 = fmul fast float %1736, 0x3FF921FB60000000
  %1766 = fmul fast float %1765, %1764
  br label %1767

; <label>:1767                                    ; preds = %1731, %1696
  %1768 = phi float [ %1756, %1731 ], [ %1666, %1696 ]
  %1769 = phi float [ %1757, %1731 ], [ %1667, %1696 ]
  %1770 = phi float [ %1758, %1731 ], [ %1668, %1696 ]
  %1771 = phi float [ %1766, %1731 ], [ 1.000000e+00, %1696 ]
  %1772 = fcmp fast ogt float %1708, 0.000000e+00
  br i1 %1772, label %1773, label %1809, !dx.controlflow.hints !65

; <label>:1773                                    ; preds = %1767
  %1774 = call float @dx.op.dot3.f32(i32 55, float %1768, float %1769, float %1770, float %1727, float %1728, float %1729)
  %1775 = fmul fast float %1774, %1727
  %1776 = fmul fast float %1774, %1728
  %1777 = fmul fast float %1774, %1729
  %1778 = fsub fast float %1775, %1768
  %1779 = fsub fast float %1776, %1769
  %1780 = fsub fast float %1777, %1770
  %1785 = call float @dx.op.dot3.f32(i32 55, float %1778, float %1779, float %1780, float %1778, float %1779, float %1780)
  %1786 = call float @dx.op.unary.f32(i32 24, float %1785)
  %1787 = fdiv fast float %1708, %1786
  %1788 = call float @dx.op.unary.f32(i32 7, float %1787)
  %1789 = fmul fast float %1788, %1778
  %1790 = fmul fast float %1788, %1779
  %1791 = fmul fast float %1788, %1780
  %1792 = fadd fast float %1789, %1768
  %1793 = fadd fast float %1790, %1769
  %1794 = fadd fast float %1791, %1770
  %1795 = call float @dx.op.dot3.f32(i32 55, float %1792, float %1793, float %1794, float %1792, float %1793, float %1794)
  %1796 = call float @dx.op.unary.f32(i32 25, float %1795)
  %1797 = fmul fast float %1796, %1708
  %1798 = call float @dx.op.unary.f32(i32 7, float %1797)
  %1799 = fmul fast float %1798, 5.000000e-01
  %1800 = fadd fast float %1799, 1.000000e+00
  %1801 = fadd fast float %1799, %1695
  %1802 = call float @dx.op.unary.f32(i32 7, float %1800)
  %1803 = call float @dx.op.unary.f32(i32 7, float %1801)
  %1804 = fdiv fast float 1.000000e+00, %1802
  %1805 = fdiv fast float %1695, %1803
  %1806 = fmul fast float %1804, %1804
  %1807 = fmul fast float %1805, %1805
  %1808 = fmul fast float %1807, %1771
  br label %1809

; <label>:1809                                    ; preds = %1773, %1767
  %1810 = phi float [ %1792, %1773 ], [ %1768, %1767 ]
  %1811 = phi float [ %1793, %1773 ], [ %1769, %1767 ]
  %1812 = phi float [ %1794, %1773 ], [ %1770, %1767 ]
  %1813 = phi float [ %1806, %1773 ], [ 1.000000e+00, %1767 ]
  %1814 = phi float [ %1808, %1773 ], [ %1771, %1767 ]
  %1820 = fmul fast float %1338, 1.000000e+02
  %1821 = call float @dx.op.unary.f32(i32 7, float %1820)
  %1822 = fmul fast float %1821, %1814
  %1823 = fadd fast float %1356, %1666
  %1824 = fadd fast float %1357, %1667
  %1825 = fadd fast float %1358, %1668
  %1826 = call float @dx.op.dot3.f32(i32 55, float %1705, float %1706, float %1707, float %1705, float %1706, float %1707)
  %1827 = call float @dx.op.dot3.f32(i32 55, float %1823, float %1824, float %1825, float %1823, float %1824, float %1825)
  %1828 = call float @dx.op.unary.f32(i32 25, float %1826)
  %1829 = call float @dx.op.unary.f32(i32 25, float %1827)
  %1830 = call float @dx.op.dot3.f32(i32 55, float %348, float %350, float %352, float %1705, float %1706, float %1707)
  %1831 = fmul fast float %1830, %1828
  %1832 = call float @dx.op.dot3.f32(i32 55, float %348, float %350, float %352, float %1823, float %1824, float %1825)
  %1833 = fmul fast float %1832, %1829
  %1834 = fadd fast float %1833, %1831
  %1835 = fmul fast float %1834, 5.000000e-01
  %1836 = fcmp fast ogt float %1338, 0.000000e+00
  br i1 %1836, label %1837, label %1857

; <label>:1837                                    ; preds = %1809
  %1838 = fmul fast float %1829, %1828
  %1839 = call float @dx.op.dot3.f32(i32 55, float %1705, float %1706, float %1707, float %1823, float %1824, float %1825)
  %1840 = fmul fast float %1828, 5.000000e-01
  %1841 = fmul fast float %1840, %1829
  %1842 = fmul fast float %1841, %1839
  %1843 = fadd fast float %1842, 5.000000e-01
  %1844 = fdiv fast float %1838, %1843
  %1845 = fmul fast float %1338, %1338
  %1846 = fmul fast float %1845, %1844
  %1847 = call float @dx.op.unary.f32(i32 7, float %1846)
  %1848 = call float @dx.op.unary.f32(i32 24, float %1847)
  %1849 = fcmp fast olt float %1835, %1848
  br i1 %1849, label %1850, label %1857

; <label>:1850                                    ; preds = %1837
  %1851 = fsub fast float -0.000000e+00, %1848
  %1852 = call float @dx.op.binary.f32(i32 35, float %1835, float %1851)
  %1853 = fadd fast float %1852, %1848
  %1854 = fmul fast float %1853, %1853
  %1855 = fmul fast float %1848, 4.000000e+00
  %1856 = fdiv fast float %1854, %1855
  br label %1857

; <label>:1857                                    ; preds = %1850, %1837, %1809
  ; Duplicate horizon block %1860 deleted: %1882 was identical to %1859.
  %1858 = phi float [ %1856, %1850 ], [ %1835, %1837 ], [ %1835, %1809 ]
  %1859 = call float @dx.op.unary.f32(i32 7, float %1858)
  %1883 = fadd fast float %1859, %73
  %1886 = fmul fast float %1883, %dpl.invwrap2
  %1887 = call float @dx.op.unary.f32(i32 7, float %1886)
  br i1 %2015, label %dpl.area_diff, label %dpl.area_diff_done

dpl.area_diff:
  %1888 = call float @dx.op.dot3.f32(i32 55, float %1077, float %1078, float %1079, float %1682, float %1683, float %1684)
  %1889 = call float @dx.op.dot3.f32(i32 55, float %348, float %350, float %352, float %1682, float %1683, float %1684)
  %1891 = fcmp fast ogt float %1889, 0.000000e+00
  %1892 = fmul fast float %1859, %75
  %1893 = fadd fast float %1887, %1892
  %1894 = select i1 %1891, float %1887, float %1893
  %1895 = fsub fast float -0.000000e+00, %1888
  %1896 = call float @dx.op.unary.f32(i32 7, float %1895)
  %1897 = fsub fast float %1894, %1887
  %1898 = fmul fast float %1897, %1896
  %1899 = fadd fast float %1898, %1887
  %dpl.adiff = fmul fast float %1899, %1813
  br label %dpl.area_diff_done

dpl.area_diff_done:
  %1900 = phi float [ %dpl.adiff, %dpl.area_diff ], [ 0.000000e+00, %1857 ]
  br i1 %dpl.hspec, label %dpl.area_spec, label %1991

dpl.area_spec:
  %1815 = call float @dx.op.dot3.f32(i32 55, float %1810, float %1811, float %1812, float %1810, float %1811, float %1812)
  %1816 = call float @dx.op.unary.f32(i32 25, float %1815)
  %1817 = fmul fast float %1816, %1810
  %1818 = fmul fast float %1816, %1811
  %1819 = fmul fast float %1816, %1812
  %1901 = fadd fast float %1817, %1077
  %1902 = fadd fast float %1818, %1078
  %1903 = fadd fast float %1819, %1079
  %1904 = call float @dx.op.dot3.f32(i32 55, float %1901, float %1902, float %1903, float %1901, float %1902, float %1903)
  %1905 = call float @dx.op.unary.f32(i32 25, float %1904)
  %1906 = fmul fast float %1905, %1901
  %1907 = fmul fast float %1905, %1902
  %1908 = fmul fast float %1905, %1903
  %1912 = call float @dx.op.dot3.f32(i32 55, float %348, float %350, float %352, float %1906, float %1907, float %1908)
  %1913 = call float @dx.op.unary.f32(i32 7, float %1912)
  %1914 = call float @dx.op.dot3.f32(i32 55, float %1077, float %1078, float %1079, float %1906, float %1907, float %1908)
  %1915 = call float @dx.op.unary.f32(i32 7, float %1914)
  %1916 = fmul fast float %1695, %1695
  %1918 = fadd fast float %1916, -1.000000e+00
  %1919 = fmul fast float %1913, %1913
  %1920 = fmul fast float %1919, %1918
  %1921 = fadd fast float %1920, 1.000000e+00
  %1922 = fmul fast float %1921, %1921
  %1923 = fmul fast float %1922, 0x400921FB60000000
  %1924 = fdiv fast float %1916, %1923
  %1925 = fmul fast float %1695, 5.000000e-01
  %1926 = fsub fast float 1.000000e+00, %1925
  %1927 = fadd fast float %dpl.ndotv, %1887
  %1928 = fmul fast float %1927, %1926
  %1929 = fadd fast float %1928, %1695
  %1930 = fdiv fast float 2.500000e-01, %1929
  %1931 = fmul fast float %1915, 0x4016380B20000000
  %1932 = fsub fast float 0xC01BEEC180000000, %1931
  %1933 = fmul fast float %1932, %1915
  %1934 = call float @dx.op.unary.f32(i32 21, float %1933)
  %1935 = fmul fast float %1930, %1924
  %1936 = fmul fast float %1934, %1935
  br label %1991

; <label>:1937                                    ; preds = %1671
  %1938 = call float @dx.op.dot3.f32(i32 55, float %348, float %350, float %352, float %1682, float %1683, float %1684)
  %1939 = fadd fast float %1938, %73
  %1942 = fmul fast float %1939, %dpl.invwrap2
  %1943 = call float @dx.op.unary.f32(i32 7, float %1942)
  br i1 %2015, label %dpl.pt_diff, label %dpl.pt_diff_done

dpl.pt_diff:
  %1980 = call float @dx.op.dot3.f32(i32 55, float %1077, float %1078, float %1079, float %1682, float %1683, float %1684)
  %1982 = fcmp fast ogt float %1938, 0.000000e+00
  %1983 = fmul fast float %1938, %75
  %1984 = fsub fast float %1943, %1983
  %1985 = select i1 %1982, float %1943, float %1984
  %1986 = fsub fast float -0.000000e+00, %1980
  %1987 = call float @dx.op.unary.f32(i32 7, float %1986)
  %1988 = fsub fast float %1985, %1943
  %1989 = fmul fast float %1988, %1987
  %dpl.pdiff = fadd fast float %1989, %1943
  br label %dpl.pt_diff_done

dpl.pt_diff_done:
  %1990 = phi float [ %dpl.pdiff, %dpl.pt_diff ], [ 0.000000e+00, %1937 ]
  br i1 %dpl.hspec, label %dpl.pt_spec, label %1991

dpl.pt_spec:
  %dpl.pr0 = lshr i32 %1336, 24
  %dpl.pr1 = uitofp i32 %dpl.pr0 to float
  %dpl.pr2 = fmul fast float %dpl.pr1, 0x3F80204080000000
  %dpl.pr3 = call float @dx.op.binary.f32(i32 35, float %dpl.pr2, float 0x3FA47AE140000000)
  %dpl.pr4 = call float @dx.op.binary.f32(i32 36, float %dpl.pr3, float 1.000000e+00)
  %dpl.pr5 = fmul fast float %dpl.pr4, %dpl.pr4
  %1944 = fadd fast float %1682, %1077
  %1945 = fadd fast float %1683, %1078
  %1946 = fadd fast float %1684, %1079
  %1947 = call float @dx.op.dot3.f32(i32 55, float %1944, float %1945, float %1946, float %1944, float %1945, float %1946)
  %1948 = call float @dx.op.unary.f32(i32 25, float %1947)
  %1949 = fmul fast float %1948, %1944
  %1950 = fmul fast float %1948, %1945
  %1951 = fmul fast float %1948, %1946
  %1955 = call float @dx.op.dot3.f32(i32 55, float %348, float %350, float %352, float %1949, float %1950, float %1951)
  %1956 = call float @dx.op.unary.f32(i32 7, float %1955)
  %1957 = call float @dx.op.dot3.f32(i32 55, float %1077, float %1078, float %1079, float %1949, float %1950, float %1951)
  %1958 = call float @dx.op.unary.f32(i32 7, float %1957)
  %1959 = fmul fast float %dpl.pr5, %dpl.pr5
  %1961 = fadd fast float %1959, -1.000000e+00
  %1962 = fmul fast float %1956, %1956
  %1963 = fmul fast float %1962, %1961
  %1964 = fadd fast float %1963, 1.000000e+00
  %1965 = fmul fast float %1964, %1964
  %1966 = fmul fast float %1965, 0x400921FB60000000
  %1967 = fdiv fast float %1959, %1966
  %1968 = fmul fast float %dpl.pr5, 5.000000e-01
  %1969 = fsub fast float 1.000000e+00, %1968
  %1970 = fadd fast float %dpl.ndotv, %1943
  %1971 = fmul fast float %1970, %1969
  %1972 = fadd fast float %1971, %dpl.pr5
  %1973 = fdiv fast float 2.500000e-01, %1972
  %1974 = fmul fast float %1958, 0x4016380B20000000
  %1975 = fsub fast float 0xC01BEEC180000000, %1974
  %1976 = fmul fast float %1975, %1958
  %1977 = call float @dx.op.unary.f32(i32 21, float %1976)
  %1978 = fmul fast float %1973, %1967
  %1979 = fmul fast float %1977, %1978
  br label %1991

; <label>:1991                                    ; preds = %dpl.pt_spec, %dpl.pt_diff_done, %dpl.area_spec, %dpl.area_diff_done
  %1992 = phi float [ %1822, %dpl.area_spec ], [ 0.000000e+00, %dpl.area_diff_done ], [ 1.000000e+00, %dpl.pt_spec ], [ 0.000000e+00, %dpl.pt_diff_done ]
  %1993 = phi float [ %1900, %dpl.area_spec ], [ %1900, %dpl.area_diff_done ], [ %1990, %dpl.pt_spec ], [ %1990, %dpl.pt_diff_done ]
  %1994 = phi float [ %1936, %dpl.area_spec ], [ 0.000000e+00, %dpl.area_diff_done ], [ %1979, %dpl.pt_spec ], [ 0.000000e+00, %dpl.pt_diff_done ]
  br label %2007

; <label>:2007                                    ; preds = %1991
  %dpl.df = fmul fast float %1993, 0x3FD45F3060000000
  %2017 = fmul fast float %1690, %dpl.df
  %2018 = fmul fast float %1691, %dpl.df
  %2019 = fmul fast float %1692, %dpl.df
  %2022 = uitofp i32 %2021 to float
  %2023 = fmul fast float %2022, 0x3F847AE140000000
  %dpl.sf0 = fmul fast float %1992, %1994
  %dpl.sf = fmul fast float %dpl.sf0, %2023
  %2024 = fmul fast float %1690, %dpl.sf
  %2025 = fmul fast float %1691, %dpl.sf
  %2026 = fmul fast float %1692, %dpl.sf
  %2027 = fadd fast float %2017, %1310
  %2028 = fadd fast float %2018, %1311
  %2029 = fadd fast float %2019, %1312
  %2030 = fadd fast float %2024, %1313
  %2031 = fadd fast float %2025, %1314
  %2032 = fadd fast float %2026, %1315
  br label %1365

; <label>:2033                                    ; preds = %1365
  br label %2034
"""

    # ---- SECTION D: Unified Env Probe loop (direct wpos, no 2x 4x4 unproj, no dead t37/waveAnyTrue) + store ----
    if binocular:
        store_tail = """  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %1, i32 %60, i32 %62, i32 %58, float %2963, float %2964, float %2965, float %2963, i8 15)
  br i1 %dpl.copy_e2, label %dpl.store_r, label %2966

dpl.store_r:
  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %1, i32 %60, i32 %62, i32 1, float %2963, float %2964, float %2965, float %2963, i8 15)
  br label %2966

; <label>:2966                                    ; preds = %dpl.store_r, %2940, %dpl.binoc, %0
  ret void
}
"""
    else:
        store_tail = """  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %1, i32 %60, i32 %62, i32 %58, float %2963, float %2964, float %2965, float %2963, i8 15)
  br label %2966

; <label>:2966                                    ; preds = %2940, %0
  ret void
}
"""

    section_d = f"""
; <label>:2034                                    ; preds = %2033, %1301
  %2035 = phi float [ %1204, %1301 ], [ %1366, %2033 ]
  %2036 = phi float [ %1205, %1301 ], [ %1367, %2033 ]
  %2037 = phi float [ %1206, %1301 ], [ %1368, %2033 ]
  %2038 = phi float [ %1207, %1301 ], [ %1369, %2033 ]
  %2039 = phi float [ %1208, %1301 ], [ %1370, %2033 ]
  %2040 = phi float [ %1209, %1301 ], [ %1371, %2033 ]
  %2041 = lshr i32 %1066, 5
  %2042 = lshr i32 %1067, 5
  br i1 %1221, label %2063, label %2043

; <label>:2043                                    ; preds = %2034
  %2044 = uitofp i32 %1066 to float
  %2046 = icmp eq i32 %55, 2
  %2047 = fadd fast float %1237, %2044
  %2048 = select i1 %2046, float %2047, float %2044
  %2049 = fmul float %2048, 5.000000e-01
  %2050 = fptoui float %2049 to i32
  %2052 = fptoui float %127 to i32
  %2053 = lshr i32 %2052, 1
  %2054 = lshr i32 %2050, 5
  %2056 = icmp ult i32 %2050, %2053
  br i1 %2056, label %2063, label %2057

; <label>:2057                                    ; preds = %2043
  %2058 = add nuw i32 %2053, 31
  %2059 = lshr i32 %2058, 5
  %2060 = sub i32 %2050, %2053
  %2061 = lshr i32 %2060, 5
  %2062 = add nuw nsw i32 %2061, %2059
  br label %2063

; <label>:2063                                    ; preds = %2057, %2043, %2034
  %2064 = phi i32 [ %2062, %2057 ], [ %2054, %2043 ], [ %2041, %2034 ]
  %2066 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle %19, i32 0)
  %2067 = extractvalue %dx.types.CBufRet.i32 %2066, 0
  %2068 = extractvalue %dx.types.CBufRet.i32 %2066, 1
  %2069 = add i32 %2067, -1
  %2070 = add i32 %2068, -1
  %2071 = call i32 @dx.op.binary.i32(i32 40, i32 %2064, i32 %2069)
  %2072 = call i32 @dx.op.binary.i32(i32 40, i32 %2042, i32 %2070)
  %2073 = mul i32 %2067, %2072
  %2074 = add i32 %2073, %2071
  %2075 = extractvalue %dx.types.CBufRet.i32 %2066, 3
  %2238 = call %dx.types.ResRet.i32 @dx.op.bufferLoad.i32(i32 68, %dx.types.Handle %7, i32 %2074, i32 0)
  %2239 = extractvalue %dx.types.ResRet.i32 %2238, 0
  %2240 = call i32 @dx.op.waveActiveBit.i32(i32 120, i32 %2239, i8 1)
  %2241 = icmp eq i32 %2240, 0
  br i1 %2241, label %2452, label %2242

; <label>:2242                                    ; preds = %2063
  br label %2243

; <label>:2243                                    ; preds = %2258, %2242
  %2245 = phi float [ %2260, %2258 ], [ 0.000000e+00, %2242 ]
  %2246 = phi float [ %2261, %2258 ], [ 0.000000e+00, %2242 ]
  %2247 = phi float [ %2262, %2258 ], [ 0.000000e+00, %2242 ]
  %2248 = phi float [ %2263, %2258 ], [ 0.000000e+00, %2242 ]
  %2249 = phi float [ %2264, %2258 ], [ -1.000000e+00, %2242 ]
  %2250 = phi i32 [ %2253, %2258 ], [ %2240, %2242 ]
  %2251 = call i32 @dx.op.unaryBits.i32(i32 32, i32 %2250)
  %2252 = add i32 %2250, -1
  %2253 = and i32 %2252, %2250
  %2254 = and i32 %2251, 31
  %2255 = shl i32 1, %2254
  %2256 = and i32 %2255, %2239
  %2257 = icmp eq i32 %2256, 0
  br i1 %2257, label %2258, label %2266

; <label>:2258                                    ; preds = %2339, %2273, %2266, %2243
  %2260 = phi float [ %2245, %2266 ], [ %2245, %2243 ], [ %2447, %2339 ], [ %2245, %2273 ]
  %2261 = phi float [ %2246, %2266 ], [ %2246, %2243 ], [ %2448, %2339 ], [ %2246, %2273 ]
  %2262 = phi float [ %2247, %2266 ], [ %2247, %2243 ], [ %2449, %2339 ], [ %2247, %2273 ]
  %2263 = phi float [ %2248, %2266 ], [ %2248, %2243 ], [ %2450, %2339 ], [ %2248, %2273 ]
  %2264 = phi float [ %2249, %2266 ], [ %2249, %2243 ], [ %2436, %2339 ], [ %2249, %2273 ]
  %2265 = icmp eq i32 %2253, 0
  br i1 %2265, label %2451, label %2243

; <label>:2266                                    ; preds = %2243
  %2267 = shl i32 %2251, 3
  %2268 = or i32 %2267, 5
  %2269 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle %19, i32 %2268)
  %2270 = extractvalue %dx.types.CBufRet.i32 %2269, 3
  %2271 = and i32 %2270, 16776960
  %2272 = icmp eq i32 %2271, 0
  br i1 %2272, label %2258, label %2273

; <label>:2273                                    ; preds = %2266
  %2274 = or i32 %2267, 1
  %2275 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %19, i32 %2274)
  %2276 = extractvalue %dx.types.CBufRet.f32 %2275, 0
  %2277 = extractvalue %dx.types.CBufRet.f32 %2275, 1
  %2278 = extractvalue %dx.types.CBufRet.f32 %2275, 2
  %2279 = add nsw i32 %2274, 1
  %2280 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %19, i32 %2279)
  %2281 = extractvalue %dx.types.CBufRet.f32 %2280, 0
  %2282 = extractvalue %dx.types.CBufRet.f32 %2280, 1
  %2283 = extractvalue %dx.types.CBufRet.f32 %2280, 2
  %2284 = or i32 %2267, 3
  %2285 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %19, i32 %2284)
  %2286 = extractvalue %dx.types.CBufRet.f32 %2285, 0
  %2287 = extractvalue %dx.types.CBufRet.f32 %2285, 1
  %2288 = extractvalue %dx.types.CBufRet.f32 %2285, 2
  %2289 = add nsw i32 %2284, 1
  %2290 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %19, i32 %2289)
  %2291 = extractvalue %dx.types.CBufRet.f32 %2290, 0
  %2292 = extractvalue %dx.types.CBufRet.f32 %2290, 1
  %2293 = extractvalue %dx.types.CBufRet.f32 %2290, 2
  %2294 = call float @dx.op.dot4.f32(i32 56, float %2276, float %2281, float %2286, float %2291, float %dpl.wx, float %dpl.wy, float %dpl.wz, float 1.000000e+00)
  %2295 = call float @dx.op.dot4.f32(i32 56, float %2277, float %2282, float %2287, float %2292, float %dpl.wx, float %dpl.wy, float %dpl.wz, float 1.000000e+00)
  %2296 = call float @dx.op.dot4.f32(i32 56, float %2278, float %2283, float %2288, float %2293, float %dpl.wx, float %dpl.wy, float %dpl.wz, float 1.000000e+00)
  %2297 = extractvalue %dx.types.CBufRet.f32 %2280, 3
  %2298 = or i32 %2267, 7
  %2299 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %19, i32 %2298)
  %2300 = extractvalue %dx.types.CBufRet.f32 %2299, 0
  %2301 = extractvalue %dx.types.CBufRet.f32 %2299, 1
  %2302 = extractvalue %dx.types.CBufRet.f32 %2299, 2
  %2303 = call float @dx.op.unary.f32(i32 6, float %2294)
  %2304 = call float @dx.op.unary.f32(i32 6, float %2295)
  %2305 = call float @dx.op.unary.f32(i32 6, float %2296)
  %2306 = fsub fast float 1.000000e+00, %2303
  %2307 = fsub fast float 1.000000e+00, %2304
  %2308 = fsub fast float 1.000000e+00, %2305
  %2309 = fmul fast float %2306, %2300
  %2310 = fmul fast float %2307, %2301
  %2311 = fmul fast float %2308, %2302
  %2312 = call float @dx.op.binary.f32(i32 36, float %2310, float %2311)
  %2313 = call float @dx.op.binary.f32(i32 36, float %2309, float %2312)
  %2314 = call float @dx.op.unary.f32(i32 7, float %2313)
  %2315 = fmul fast float %2314, %2297
  %2316 = fcmp fast ogt float %2315, {_lit(1e-4)}
  br i1 %2316, label %2317, label %2258, !dx.controlflow.hints !66

; <label>:2317                                    ; preds = %2273
  %2318 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle %19, i32 %2298)
  %2319 = extractvalue %dx.types.CBufRet.i32 %2318, 3
  %2320 = and i32 %2319, 1
  %2321 = icmp eq i32 %2320, 0
  br i1 %2321, label %2339, label %2322, !dx.controlflow.hints !67

; <label>:2322                                    ; preds = %2317
  %2323 = call float @dx.op.dot3.f32(i32 55, float %2276, float %2281, float %2286, float %348, float %350, float %352)
  %2324 = call float @dx.op.dot3.f32(i32 55, float %2277, float %2282, float %2287, float %348, float %350, float %352)
  %2325 = call float @dx.op.dot3.f32(i32 55, float %2278, float %2283, float %2288, float %348, float %350, float %352)
  %2326 = add i32 %2274, 5
  %2327 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %19, i32 %2326)
  %2328 = extractvalue %dx.types.CBufRet.f32 %2327, 0
  %2329 = extractvalue %dx.types.CBufRet.f32 %2327, 1
  %2330 = extractvalue %dx.types.CBufRet.f32 %2327, 2
  %2331 = fmul fast float %2328, %2323
  %2332 = fmul fast float %2329, %2324
  %2333 = fmul fast float %2330, %2325
  %2334 = call float @dx.op.dot3.f32(i32 55, float %2331, float %2332, float %2333, float %2331, float %2332, float %2333)
  %2335 = call float @dx.op.unary.f32(i32 25, float %2334)
  %2336 = fmul fast float %2331, %2335
  %2337 = fmul fast float %2332, %2335
  %2338 = fmul fast float %2333, %2335
  br label %2339

; <label>:2339                                    ; preds = %2322, %2317
  %2340 = phi float [ %2336, %2322 ], [ %348, %2317 ]
  %2341 = phi float [ %2337, %2322 ], [ %350, %2317 ]
  %2342 = phi float [ %2338, %2322 ], [ %352, %2317 ]
  %2343 = and i32 %2270, 255
  %2346 = call float @dx.op.binary.f32(i32 35, float %2340, float 0.000000e+00)
  %2347 = call float @dx.op.binary.f32(i32 35, float %2341, float 0.000000e+00)
  %2348 = call float @dx.op.binary.f32(i32 35, float %2342, float 0.000000e+00)
  %2349 = fmul fast float %2346, %2346
  %2350 = fmul fast float %2347, %2347
  %2351 = fmul fast float %2348, %2348
  %2352 = fsub fast float -0.000000e+00, %2340
  %2353 = fsub fast float -0.000000e+00, %2341
  %2354 = fsub fast float -0.000000e+00, %2342
  %2355 = call float @dx.op.binary.f32(i32 35, float %2352, float 0.000000e+00)
  %2356 = call float @dx.op.binary.f32(i32 35, float %2353, float 0.000000e+00)
  %2357 = call float @dx.op.binary.f32(i32 35, float %2354, float 0.000000e+00)
  %2358 = fmul fast float %2355, %2355
  %2359 = fmul fast float %2356, %2356
  %2360 = fmul fast float %2357, %2357
  %2361 = mul nuw nsw i32 %2343, 6
  %2362 = add nuw nsw i32 %2361, 257
  %2363 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %19, i32 %2362)
  %2364 = extractvalue %dx.types.CBufRet.f32 %2363, 0
  %2365 = extractvalue %dx.types.CBufRet.f32 %2363, 1
  %2366 = extractvalue %dx.types.CBufRet.f32 %2363, 2
  %2367 = fmul fast float %2364, %2349
  %2368 = fmul fast float %2365, %2349
  %2369 = fmul fast float %2366, %2349
  %2370 = or i32 %2361, 1
  %2371 = add nuw nsw i32 %2370, 257
  %2372 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %19, i32 %2371)
  %2373 = extractvalue %dx.types.CBufRet.f32 %2372, 0
  %2374 = extractvalue %dx.types.CBufRet.f32 %2372, 1
  %2375 = extractvalue %dx.types.CBufRet.f32 %2372, 2
  %2379 = call float @dx.op.tertiary.f32(i32 46, float %2373, float %2358, float %2367)
  %2380 = call float @dx.op.tertiary.f32(i32 46, float %2374, float %2358, float %2368)
  %2381 = call float @dx.op.tertiary.f32(i32 46, float %2375, float %2358, float %2369)
  %2382 = add nuw nsw i32 %2361, 259
  %2383 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %19, i32 %2382)
  %2384 = extractvalue %dx.types.CBufRet.f32 %2383, 0
  %2385 = extractvalue %dx.types.CBufRet.f32 %2383, 1
  %2386 = extractvalue %dx.types.CBufRet.f32 %2383, 2
  %2390 = call float @dx.op.tertiary.f32(i32 46, float %2384, float %2350, float %2379)
  %2391 = call float @dx.op.tertiary.f32(i32 46, float %2385, float %2350, float %2380)
  %2392 = call float @dx.op.tertiary.f32(i32 46, float %2386, float %2350, float %2381)
  %2393 = add nuw nsw i32 %2361, 260
  %2394 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %19, i32 %2393)
  %2395 = extractvalue %dx.types.CBufRet.f32 %2394, 0
  %2396 = extractvalue %dx.types.CBufRet.f32 %2394, 1
  %2397 = extractvalue %dx.types.CBufRet.f32 %2394, 2
  %2401 = call float @dx.op.tertiary.f32(i32 46, float %2395, float %2359, float %2390)
  %2402 = call float @dx.op.tertiary.f32(i32 46, float %2396, float %2359, float %2391)
  %2403 = call float @dx.op.tertiary.f32(i32 46, float %2397, float %2359, float %2392)
  %2404 = add nuw nsw i32 %2361, 261
  %2405 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %19, i32 %2404)
  %2406 = extractvalue %dx.types.CBufRet.f32 %2405, 0
  %2407 = extractvalue %dx.types.CBufRet.f32 %2405, 1
  %2408 = extractvalue %dx.types.CBufRet.f32 %2405, 2
  %2412 = call float @dx.op.tertiary.f32(i32 46, float %2406, float %2351, float %2401)
  %2413 = call float @dx.op.tertiary.f32(i32 46, float %2407, float %2351, float %2402)
  %2414 = call float @dx.op.tertiary.f32(i32 46, float %2408, float %2351, float %2403)
  %2415 = add nuw nsw i32 %2361, 262
  %2416 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %19, i32 %2415)
  %2417 = extractvalue %dx.types.CBufRet.f32 %2416, 0
  %2418 = extractvalue %dx.types.CBufRet.f32 %2416, 1
  %2419 = extractvalue %dx.types.CBufRet.f32 %2416, 2
  %2423 = call float @dx.op.tertiary.f32(i32 46, float %2417, float %2360, float %2412)
  %2424 = call float @dx.op.tertiary.f32(i32 46, float %2418, float %2360, float %2413)
  %2425 = call float @dx.op.tertiary.f32(i32 46, float %2419, float %2360, float %2414)
  %2426 = add i32 %2274, 5
  %2427 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %19, i32 %2426)
  %2428 = extractvalue %dx.types.CBufRet.f32 %2427, 3
  %2429 = fsub fast float %2428, %2249
  %2430 = call float @dx.op.unary.f32(i32 7, float %2429)
  %2431 = fmul fast float %2430, %2315
  %2432 = fcmp fast ogt float %2249, 0.000000e+00
  %2433 = select i1 %2432, float %2249, float %2428
  %2434 = fsub fast float %2428, %2433
  %2435 = fmul fast float %2434, %2315
  %2436 = fadd fast float %2435, %2433
  %2437 = fsub fast float 1.000000e+00, %2431
  %2440 = fmul fast float %2437, %2245
  %2441 = fmul fast float %2437, %2246
  %2442 = fmul fast float %2437, %2247
  %2443 = fmul fast float %2437, %2248
  %2447 = call float @dx.op.tertiary.f32(i32 46, float %2423, float %2315, float %2440)
  %2448 = call float @dx.op.tertiary.f32(i32 46, float %2424, float %2315, float %2441)
  %2449 = call float @dx.op.tertiary.f32(i32 46, float %2425, float %2315, float %2442)
  %2450 = fadd fast float %2443, %2315
  br label %2258

; <label>:2451                                    ; preds = %2258
  br label %2452

; <label>:2452                                    ; preds = %2451, %2063
  %2454 = phi float [ 0.000000e+00, %2063 ], [ %2260, %2451 ]
  %2455 = phi float [ 0.000000e+00, %2063 ], [ %2261, %2451 ]
  %2456 = phi float [ 0.000000e+00, %2063 ], [ %2262, %2451 ]
  %2457 = phi float [ 0.000000e+00, %2063 ], [ %2263, %2451 ]
  %2458 = fcmp fast olt float %2457, 1.000000e+00
  br i1 %2458, label %2459, label %2549, !dx.controlflow.hints !68

; <label>:2459                                    ; preds = %2452
  %2460 = call float @dx.op.binary.f32(i32 35, float %348, float 0.000000e+00)
  %2461 = call float @dx.op.binary.f32(i32 35, float %350, float 0.000000e+00)
  %2462 = call float @dx.op.binary.f32(i32 35, float %352, float 0.000000e+00)
  %2463 = fmul fast float %2460, %2460
  %2464 = fmul fast float %2461, %2461
  %2465 = fmul fast float %2462, %2462
  %2466 = call float @dx.op.binary.f32(i32 35, float %349, float 0.000000e+00)
  %2467 = call float @dx.op.binary.f32(i32 35, float %351, float 0.000000e+00)
  %2468 = call float @dx.op.binary.f32(i32 35, float %353, float 0.000000e+00)
  %2469 = fmul fast float %2466, %2466
  %2470 = fmul fast float %2467, %2467
  %2471 = fmul fast float %2468, %2468
  %2472 = mul i32 %2075, 6
  %2473 = add i32 %2472, 257
  %2474 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %19, i32 %2473)
  %2475 = extractvalue %dx.types.CBufRet.f32 %2474, 0
  %2476 = extractvalue %dx.types.CBufRet.f32 %2474, 1
  %2477 = extractvalue %dx.types.CBufRet.f32 %2474, 2
  %2478 = fmul fast float %2475, %2463
  %2479 = fmul fast float %2476, %2463
  %2480 = fmul fast float %2477, %2463
  %2481 = or i32 %2472, 1
  %2482 = add i32 %2481, 257
  %2483 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %19, i32 %2482)
  %2484 = extractvalue %dx.types.CBufRet.f32 %2483, 0
  %2485 = extractvalue %dx.types.CBufRet.f32 %2483, 1
  %2486 = extractvalue %dx.types.CBufRet.f32 %2483, 2
  %2490 = call float @dx.op.tertiary.f32(i32 46, float %2484, float %2469, float %2478)
  %2491 = call float @dx.op.tertiary.f32(i32 46, float %2485, float %2469, float %2479)
  %2492 = call float @dx.op.tertiary.f32(i32 46, float %2486, float %2469, float %2480)
  %2493 = add i32 %2472, 259
  %2494 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %19, i32 %2493)
  %2495 = extractvalue %dx.types.CBufRet.f32 %2494, 0
  %2496 = extractvalue %dx.types.CBufRet.f32 %2494, 1
  %2497 = extractvalue %dx.types.CBufRet.f32 %2494, 2
  %2501 = call float @dx.op.tertiary.f32(i32 46, float %2495, float %2464, float %2490)
  %2502 = call float @dx.op.tertiary.f32(i32 46, float %2496, float %2464, float %2491)
  %2503 = call float @dx.op.tertiary.f32(i32 46, float %2497, float %2464, float %2492)
  %2504 = add i32 %2472, 260
  %2505 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %19, i32 %2504)
  %2506 = extractvalue %dx.types.CBufRet.f32 %2505, 0
  %2507 = extractvalue %dx.types.CBufRet.f32 %2505, 1
  %2508 = extractvalue %dx.types.CBufRet.f32 %2505, 2
  %2512 = call float @dx.op.tertiary.f32(i32 46, float %2506, float %2470, float %2501)
  %2513 = call float @dx.op.tertiary.f32(i32 46, float %2507, float %2470, float %2502)
  %2514 = call float @dx.op.tertiary.f32(i32 46, float %2508, float %2470, float %2503)
  %2515 = add i32 %2472, 261
  %2516 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %19, i32 %2515)
  %2517 = extractvalue %dx.types.CBufRet.f32 %2516, 0
  %2518 = extractvalue %dx.types.CBufRet.f32 %2516, 1
  %2519 = extractvalue %dx.types.CBufRet.f32 %2516, 2
  %2523 = call float @dx.op.tertiary.f32(i32 46, float %2517, float %2465, float %2512)
  %2524 = call float @dx.op.tertiary.f32(i32 46, float %2518, float %2465, float %2513)
  %2525 = call float @dx.op.tertiary.f32(i32 46, float %2519, float %2465, float %2514)
  %2526 = add i32 %2472, 262
  %2527 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %19, i32 %2526)
  %2528 = extractvalue %dx.types.CBufRet.f32 %2527, 0
  %2529 = extractvalue %dx.types.CBufRet.f32 %2527, 1
  %2530 = extractvalue %dx.types.CBufRet.f32 %2527, 2
  %2534 = call float @dx.op.tertiary.f32(i32 46, float %2528, float %2471, float %2523)
  %2535 = call float @dx.op.tertiary.f32(i32 46, float %2529, float %2471, float %2524)
  %2536 = call float @dx.op.tertiary.f32(i32 46, float %2530, float %2471, float %2525)
  %2542 = fsub fast float 1.000000e+00, %2457
  %2546 = call float @dx.op.tertiary.f32(i32 46, float %2534, float %2542, float %2454)
  %2547 = call float @dx.op.tertiary.f32(i32 46, float %2535, float %2542, float %2455)
  %2548 = call float @dx.op.tertiary.f32(i32 46, float %2536, float %2542, float %2456)
  br label %2549

; <label>:2549                                    ; preds = %2459, %2452
  %2550 = phi float [ %2546, %2459 ], [ %2454, %2452 ]
  %2551 = phi float [ %2547, %2459 ], [ %2455, %2452 ]
  %2552 = phi float [ %2548, %2459 ], [ %2456, %2452 ]
  %2553 = phi float [ 1.000000e+00, %2459 ], [ %2457, %2452 ]
  %2554 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %22, i32 11)
  %2555 = extractvalue %dx.types.CBufRet.f32 %2554, 0
  %2556 = fdiv fast float %2555, %2553
  %2941 = fmul fast float %2556, %2550
  %2942 = fmul fast float %2556, %2551
  %2943 = fmul fast float %2556, %2552
  br label %2940

; <label>:2940                                    ; preds = %2549
  %2944 = fadd float %2037, %2943
  %2945 = fadd float %2036, %2942
  %2946 = fadd float %2035, %2941
  %2947 = fadd float %2040, %2944
  %2948 = fadd float %2039, %2945
  %2949 = fadd float %2038, %2946
  %dpl.c0 = call float @dx.op.binary.f32(i32 35, float %2949, float 0.000000e+00)
  %dpl.c1 = call float @dx.op.binary.f32(i32 35, float %2948, float 0.000000e+00)
  %dpl.c2 = call float @dx.op.binary.f32(i32 35, float %2947, float 0.000000e+00)
  %2956 = call %dx.types.ResRet.f32 @dx.op.bufferLoad.f32(i32 68, %dx.types.Handle %11, i32 0, i32 0)
  %2957 = extractvalue %dx.types.ResRet.f32 %2956, 0
  %2958 = call float @dx.op.waveReadLaneFirst.f32(i32 118, float %2957)
  %2962 = fmul fast float %2958, 1.562500e-02
  %2963 = fmul fast float %2962, %dpl.c0
  %2964 = fmul fast float %2962, %dpl.c1
  %2965 = fmul fast float %2962, %dpl.c2
{store_tail}"""

    # Clean unused waveAnyTrue declaration from footer (we deleted all 8 dead calls).
    footer = re.sub(
        r'\n; Function Attrs: nounwind\ndeclare i1 @dx\.op\.waveAnyTrue\(i32, i1\) #1\n',
        '\n',
        footer,
    )

    fn_start = prefix.find('define void @cs_main_() {\n')
    if fn_start < 0:
        raise ValueError('Missing define void @cs_main_() in SDPLComputeLighting')
    header = prefix[:fn_start]
    fn_body = (
        prefix[fn_start:]
        + section_a
        + normal_body
        + sun_gate
        + csm_distant_body
        + sun_hfade_apply
        + cloud_body
        + sun_to_brdf
        + sun_brdf_body
        + section_b
        + section_c
        + section_d
    )
    return header + _name_unnamed_ssa(fn_body) + footer
