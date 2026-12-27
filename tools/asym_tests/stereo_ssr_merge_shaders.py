"""2.5 engine stereo: the deferred ambient pass takes each eye's reflections from the eye that traced them further
(2026-10-23, the brick wall that was lit differently in the two eyes, shadowcheckSBS.rdc).

Under engine stereo (Stereo/EngineStereo.cpp, feature 98) both eyes are one side-by-side frame. The SSR trace
marches each pixel's ray in its own eye's half and stops at that half's edge, so near each eye's INNER edge
(where its lens window ends and the other eye's goes on) rays leave the picture, the confidence drops and the
ambient pass falls back to the probe -- brighter than the reflection there: the right eye's left edge and the
left eye's right edge are each lit differently from the same wall in the other eye (+0.3..+0.9 and
-0.5..-1.6 log2 in the ambient output, the middle ~0). The same surface sits well inside the OTHER eye's
picture, whose rays found what this eye's could not.

The ambient pass (one fullscreen draw per eye, b1 row 53.x = 1 for the left eye) reads the SSR colour (t8) and
confidence (t9) at its own pixel, then composites

    result = probe + (exposure * colour - probe) * confidence

The twin reprojects the pixel's world position (the shader's own, from the eye's inverse in b12 rows 81-84 /
101-104) into the other eye through that eye's world->clip rows (b12 93-96 left, 113-116 right; checked
against the inverses on the capture to a quarter pixel), and where the other eye shows the same surface
(reverse-Z depth within TOLERANCE) and found more, moves towards its result by

    w = saturate((c_other - c_own) * STRENGTH)
    c = lerp(c_own, c_other, w)       colour = ((1 - w) c_own colour_own + w c_other colour_other) / c

-- the composite of lerp(own result, other result, w), so where both eyes traced the same the eye keeps its
own reflection (and its parallax) and only what it lost comes from the other eye. First-person pixels (the
hands and weapon, their own inverse) and the mono branch (b0 row 32.x == 0, the VRCAM path) are left as
they are; so is every pixel at full confidence.

Output: <FNV-1a of the original>.dxil signed containers for `stereo_merge\\` (Render/HiddenAreaShaders.cpp
group 8, CyberpunkVR_StereoMergePatch).

--ambient-eye-out DIR also writes the SSR-composite permutations (SHADERS) with the eye's view only, no merge, for
`stereo_ambient_eye\\` (shader_patches.rs group 17, CyberpunkVR_StereoAmbientEyePatch): the twin bound while no SSR
pass runs. With SSR off the confidence is 0 at every pixel, so the merge's guard (confidence below 1) lets every pixel
reproject into the other eye -- four b12 rows, a projection and three loads that change nothing, 0.25 ms a frame at
1081x1169 per eye on an RTX 3060 (and the registers of an already 127-register shader).

  py -3.13 -B stereo_ssr_merge_shaders.py --shaders DIR_WITH_ORIGINAL_DXIL --out OUT_DIR [--ambient-eye-out DIR]
"""
import argparse
import re
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'hidden_area_tests'))
import ham_shaders as ham
import dxil_container as dc

# The deferred ambient pass and its permutations in staticshader_final.cache (every pixel shader there that has
# the structure below; 19fe... is the one shadowcheckSBS.rdc ran).
SHADERS = {
    0x19fe7d5422b1206e: 'deferred ambient + SSR composite (one draw per eye)',
    0x056eafbcc8ee2a87: 'deferred ambient, permutation',
    0x2188c71b84b45ded: 'deferred ambient, permutation',
    0x68de2bc2f8971207: 'deferred ambient, permutation',
    0x6a766457f5744bdd: 'deferred ambient, permutation',
    0x710492da1c504db5: 'deferred ambient, permutation',
    0xb39515454d8975e2: 'deferred ambient, permutation',
    0xe3e6c1d2d6391955: 'deferred ambient, permutation',
}
# The ambient permutations without the SSR confidence input (t9) -- ray-traced reflections, SSR off: only the eye's
# view direction (eye_view), no merge. Found 2026-11-02 by their view direction from b12 row 0 at three sites, as above.
EYE_VIEW_ONLY = {
    0x3e66e55a562d5a52: 'deferred ambient, no SSR confidence',
    0x4b924f246e7f942d: 'deferred ambient, no SSR confidence',
    0x500518a96e1cba40: 'deferred ambient, no SSR confidence',
    0x613d2190f89b9ceb: 'deferred ambient, no SSR confidence',
    0x63496fcbd6a9b65f: 'deferred ambient, no SSR confidence',
    0x6f28d5ae4d4a1685: 'deferred ambient, no SSR confidence',
    0x70072ec8d5754627: 'deferred ambient, no SSR confidence',
    0x734a51eb31b97ac2: 'deferred ambient, no SSR confidence',
    0x8d79729b92cdcb37: 'deferred ambient, no SSR confidence',
    0xb362a6144137bf2a: 'deferred ambient, no SSR confidence',
    0xc0ca3d215f422a0c: 'deferred ambient, no SSR confidence',
    0xd16064d3f90c3cb2: 'deferred ambient, no SSR confidence',
}
# The tiled deferred light pass (8x8 compute, one dispatch per eye skipping the other half; every permutation in
# staticshader_final.cache): its specular takes the view from b12 row 0 too. eye_view(per_eye_dispatch=True), no merge.
LIGHT_PASS = {
    0x04ca186039e1f34e: 'tiled deferred lights',
    0x0a188ae486c1eef8: 'tiled deferred lights',
    0x113c2749c98ad7d6: 'tiled deferred lights',
    0x1231a5401edacf84: 'tiled deferred lights',
    0x13c550fe8dfd3c32: 'tiled deferred lights',
    0x15ed1be3d59e72a5: 'tiled deferred lights',
    0x1620d1f0dbd804e0: 'tiled deferred lights',
    0x171c20751f35471e: 'tiled deferred lights',
    0x187f113cf7fc9653: 'tiled deferred lights',
    0x1d8f7c21d7457039: 'tiled deferred lights',
    0x250b40619b111d76: 'tiled deferred lights',
    0x26ea6cc91ceb804a: 'tiled deferred lights',
    0x2822a5f81319ea65: 'tiled deferred lights',
    0x296f164da9fceea8: 'tiled deferred lights',
    0x2a0cfd5774b58f65: 'tiled deferred lights',
    0x2b5b364af64bd4f2: 'tiled deferred lights',
    0x2f4dbb335d1b1ab1: 'tiled deferred lights',
    0x30f6d328fa8c31d0: 'tiled deferred lights',
    0x31fd050136bc33b3: 'tiled deferred lights',
    0x34cd47fdabad1f90: 'tiled deferred lights',
    0x351bcc486b0f279c: 'tiled deferred lights',
    0x3bab3100fe0554a4: 'tiled deferred lights',
    0x3c0f22f19b3770bf: 'tiled deferred lights',
    0x3e5efa82a6413060: 'tiled deferred lights',
    0x47e07195e41b0b52: 'tiled deferred lights',
    0x48e019a8a4f4f49b: 'tiled deferred lights',
    0x49a52c3c7d3b20ba: 'tiled deferred lights',
    0x4ab9421834b16ad3: 'tiled deferred lights',
    0x4d78accf008a43fa: 'tiled deferred lights',
    0x509eaa6834d851f1: 'tiled deferred lights',
    0x518f688f209059ee: 'tiled deferred lights',
    0x53826c45343a7ac5: 'tiled deferred lights',
    0x53b045bf20677bf4: 'tiled deferred lights',
    0x58913de9d8133f12: 'tiled deferred lights',
    0x593990d07dee318a: 'tiled deferred lights',
    0x60badcbbe10ccb7a: 'tiled deferred lights',
    0x61ece71943374575: 'tiled deferred lights',
    0x69dd486927ef075a: 'tiled deferred lights',
    0x6c2f960fb3000d03: 'tiled deferred lights',
    0x6de8fa9909ce0cc4: 'tiled deferred lights',
    0x6ee9d44b1f126fa7: 'tiled deferred lights',
    0x700f965763aba302: 'tiled deferred lights',
    0x71d4872370b2b310: 'tiled deferred lights',
    0x72afb8a8ff3fd522: 'tiled deferred lights',
    0x78fe3f496d1cd549: 'tiled deferred lights',
    0x7970773a4ced80b7: 'tiled deferred lights',
    0x7c7a320ecb9c935b: 'tiled deferred lights',
    0x7cc7f68e2351aabf: 'tiled deferred lights',
    0x7e0958a796e3dc38: 'tiled deferred lights',
    0x81bab508da15212d: 'tiled deferred lights',
    0x84304a307b32f307: 'tiled deferred lights',
    0x8db1acfb9ef13745: 'tiled deferred lights',
    0x91be4af1a22ccc3c: 'tiled deferred lights',
    0x94b4b93690170318: 'tiled deferred lights',
    0x9981fa314d57ae9d: 'tiled deferred lights',
    0x9e6716647f70e90f: 'tiled deferred lights',
    0xa53770c7eee682be: 'tiled deferred lights',
    0xaa2b44710ed9f24b: 'tiled deferred lights',
    0xabb5f7b834de1e87: 'tiled deferred lights',
    0xaeeedf4c7025879b: 'tiled deferred lights',
    0xbcf86efc0fa3216f: 'tiled deferred lights',
    0xbd42959f1de0db6e: 'tiled deferred lights',
    0xc0363c97d79ef345: 'tiled deferred lights',
    0xc77c4034f21291ca: 'tiled deferred lights',
    0xc8950391539df973: 'tiled deferred lights',
    0xc8c9edb54ff8955c: 'tiled deferred lights',
    0xcd3a88e26a441cc9: 'tiled deferred lights',
    0xd00d3355390a0877: 'tiled deferred lights',
    0xd07c92b9ad5c9a08: 'tiled deferred lights',
    0xd2d441cd660ca547: 'tiled deferred lights',
    0xd3a693108d260112: 'tiled deferred lights',
    0xdf6fbcab9cd07625: 'tiled deferred lights',
    0xe18d1ee008432317: 'tiled deferred lights',
    0xedd7e5425573ffdd: 'tiled deferred lights',
    0xf3b9aefb9e0bce6c: 'tiled deferred lights',
    0xf92b3fc7330d0e97: 'tiled deferred lights',
    0xf947083084eb9d62: 'tiled deferred lights',
    0xfe24d3c94704ca87: 'tiled deferred lights',
}
SHADERS_251 = {
    0x04ef3108fadcff53: 'deferred ambient + SSR composite (2.51)',
    0x1db1328da04ffd51: 'deferred ambient + SSR composite (2.51)',
    0x41a65084d97ca19c: 'deferred ambient + SSR composite (2.51)',
    0x4d7542d014374dbe: 'deferred ambient + SSR composite (2.51)',
    0x6574d1f90127b20a: 'deferred ambient + SSR composite (2.51)',
    0x795bffc7070c0473: 'deferred ambient + SSR composite (2.51)',
    0x876ac9f6f404f220: 'deferred ambient + SSR composite (2.51)',
    0xe4378be9a1ccf9a0: 'deferred ambient + SSR composite (2.51)',
}
EYE_VIEW_ONLY_251 = {
    0x25998289e63b0d49: 'deferred ambient, no SSR confidence (2.51)',
    0x6c7048de4c4eec59: 'deferred ambient, no SSR confidence (2.51)',
    0x8179ec92967a7de1: 'deferred ambient, no SSR confidence (2.51)',
    0x861677b32b996b87: 'deferred ambient, no SSR confidence (2.51)',
    0x9e555846e6765897: 'deferred ambient, no SSR confidence (2.51)',
    0xa6ba774d1c95994b: 'deferred ambient, no SSR confidence (2.51)',
    0xbf09e5774f329e33: 'deferred ambient, no SSR confidence (2.51)',
    0xc08f2bf1a4ddbd67: 'deferred ambient, no SSR confidence (2.51)',
    0xcf653a3abf692c95: 'deferred ambient, no SSR confidence (2.51)',
    0xe546ed1d878f5436: 'deferred ambient, no SSR confidence (2.51)',
    0xee205fd4ee07185c: 'deferred ambient, no SSR confidence (2.51)',
    0xfd7baef5dd0511f3: 'deferred ambient, no SSR confidence (2.51)',
}
TOLERANCE = 0.03       # reverse-Z depth, relative: the same surface
STRENGTH = 4.0         # all the way to the other eye at a quarter more confidence
FORWARD_ROWS = (97, 117)   # b12 world->clip (2.51, +4 from 2.5): left eye, right eye (rows k..k+3 = clip x, y, z, w)
INVERSE_ROWS = (85, 105)   # b12 pixel->world the shader picks by eye (the twin only checks they are read)
EYE_ROW = 53           # b1: 2.51 moved eye_kind to y (lane 1, offset +852)
EYE_LANE = 1

HANDLE = r'(?m)^  (%\d+) = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 {cls}, i32 \d+, i32 {reg}, i1 false\)'
F = '%dx.types.CBufRet.f32'
I = '%dx.types.CBufRet.i32'


def handle(ir, cls, register):
    found = re.findall(HANDLE.format(cls=cls, reg=register), ir)
    if len(found) != 1:
        raise ValueError('expected one handle for class %d register %d, found %d' % (cls, register, len(found)))
    return found[0]


def one(pattern, ir, what):
    found = re.findall(pattern, ir)
    if len(found) != 1:
        raise ValueError('%s: %d matches' % (what, len(found)))
    return found[0]


def texture_load(ir, srv, what):
    return one(r'(?m)^  (%\d+) = call %dx\.types\.ResRet\.f32 @dx\.op\.textureLoad\.f32\(i32 66, %dx\.types\.Handle ' +
               re.escape(srv) + r', i32 0, i32 (%\d+), i32 (%\d+), i32 undef', ir, what)


def extract(ir, value, comp, kind='%dx.types.ResRet.f32'):
    return one(r'(?m)^  (%\d+) = extractvalue ' + re.escape(kind) + ' ' + re.escape(value) + ', %d$' % comp, ir,
               'component %d of %s' % (comp, value))


def merge(ir):
    t0, t8, t9 = (handle(ir, 0, r) for r in (0, 8, 9))
    b0, b1, b12 = (handle(ir, 2, r) for r in (0, 1, 12))
    for row in INVERSE_ROWS:
        if not re.search(r'(?m)^  %\d+ = call ' + re.escape(F) + r' @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' +
                         re.escape(b12) + ', i32 %d\\)' % row, ir):
            raise ValueError('b12 row %d is not read: not the block layout the twin knows' % row)
    if not re.search(r'(?m)^  %\d+ = call ' + re.escape(I) + r' @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' +
                     re.escape(b1) + ', i32 %d\\)' % EYE_ROW, ir):
        raise ValueError('b1 row %d (the eye) is not read' % EYE_ROW)

    # The confidence at the pixel, the branch that loads the colour only where it is > 0, and its join.
    conf_load, x, y = texture_load(ir, t9, 'SSR confidence load')
    conf = extract(ir, conf_load, 0)
    test = one(r'(?m)^  (%\d+) = fcmp fast ogt float ' + re.escape(conf) + r', 0\.000000e\+00$', ir, 'confidence test')
    colour_block, join = one(r'(?m)^  br i1 ' + re.escape(test) + r', label %(\d+), label %(\d+)', ir, 'colour branch')
    colour_load, cx, cy = texture_load(ir, t8, 'SSR colour load')
    if (cx, cy) != (x, y):
        raise ValueError('colour and confidence read different pixels')
    own = []
    for comp in range(3):
        value = extract(ir, colour_load, comp)
        own.append(one(r'(?m)^  (%\d+) = phi float \[ ' + re.escape(value) + ', %' + colour_block +
                       r' \], \[ 0\.000000e\+00, %\d+ \]$', ir, 'colour phi %d' % comp))
    depth_load, dx, dy = texture_load(ir, t0, 'depth load')
    if (dx, dy) != (x, y):
        raise ValueError('depth read at another pixel')
    depth = extract(ir, depth_load, 0)

    # Mono: b0 row 32.x == 0, the test in the entry block (read again further on).
    entry = ir[:ir.index('\n; <label>:')]
    flag_load = one(r'(?m)^  (%\d+) = call ' + re.escape(I) + r' @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' +
                    re.escape(b0) + r', i32 32\)', entry, 'stereo flag load in the entry block')
    flag = extract(ir, flag_load, 0, I)
    mono = one(r'(?m)^  (%\d+) = icmp eq i32 ' + re.escape(flag) + ', 0$', ir, 'mono test')

    # The world position: the mono inverse (b12 rows 69-72) ends in three fdivs by one w; their phis with the
    # stereo value, which is select(first person, FPP inverse, eye inverse).
    mono_start = ir.index(re.search(r'(?m)^  %\d+ = call ' + re.escape(F) + r' @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, '
                                    r'%dx\.types\.Handle ' + re.escape(b12) + r', i32 69\)', ir).group(0))
    divs = re.findall(r'(?m)^  (%\d+) = fdiv fast float %\d+, (%\d+)$', ir[mono_start:])[:3]
    if len(divs) != 3 or len({w for _, w in divs}) != 1:
        raise ValueError('mono world position: no three fdivs by one w')
    world, fpp = [], None
    for value, _ in divs:
        stereo, mono_value = one(r'(?m)^  %\d+ = phi float \[ (%\d+), %\d+ \], \[ (' + re.escape(value) + r'), %\d+ \]$', ir,
                                 'world phi of ' + value)
        world.append(one(r'(?m)^  (%\d+) = phi float \[ ' + re.escape(stereo) + r', %\d+ \], \[ ' + re.escape(mono_value) +
                         r', %\d+ \]$', ir, 'world phi'))
        flag_fpp = one(r'(?m)^  ' + re.escape(stereo) + r' = select i1 (%\d+), float %\d+, float %\d+$', ir, 'first-person select')
        if fpp not in (None, flag_fpp):
            raise ValueError('world components picked by different selects')
        fpp = flag_fpp

    # Split the join after its phis: everything that followed moves to %sm.join, so its successors' phis name
    # %sm.join as their predecessor, and every later use of the confidence and colour takes the merged value.
    head = re.search(r'(?m)^; <label>:' + join + r' .*\n((?:  %\d+ = phi .*\n)+)', ir)
    if not head:
        raise ValueError('join block %s has no phis' % join)
    cut = head.end()
    tail = re.sub(r', %' + join + r' \]', ', %sm.join ]', ir[cut:])
    for old, new in zip([conf] + own, ['%sm.c', '%sm.r', '%sm.g', '%sm.b']):
        tail = re.sub(re.escape(old) + r'\b', new, tail)

    lit = ham.lit
    rows = ['  %%sm.row%d = add i32 %%sm.base, %d' % (k, k) for k in (1, 2, 3)]
    for k in range(4):
        index = '%sm.base' if k == 0 else '%%sm.row%d' % k
        rows.append('  %%sm.m%d = call %s @dx.op.cbufferLoadLegacy.f32(i32 59, %%dx.types.Handle %s, i32 %s)' % (k, F, b12, index))
        rows += ['  %%sm.m%d%s = extractvalue %s %%sm.m%d, %d' % (k, 'xyzw'[c], F, k, c) for c in range(4)]
        rows.append('  %%sm.d%d = call float @dx.op.dot3.f32(i32 55, float %%sm.m%dx, float %%sm.m%dy, float %%sm.m%dz, '
                    'float %s, float %s, float %s)' % (k, k, k, k, world[0], world[1], world[2]))
        rows.append('  %%sm.c%d = fadd fast float %%sm.d%d, %%sm.m%dw' % (k, k, k))
    load = lambda name, srv: ('  %%sm.%s = call %%dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32 66, %%dx.types.Handle %s, '
                              'i32 0, i32 %%sm.tx, i32 %%sm.ty, i32 undef, i32 undef, i32 undef, i32 undef)' % (name, srv))
    body = [
        '  %sm.stereo = xor i1 ' + mono + ', true',
        '  %sm.part = fcmp fast olt float ' + conf + ', 1.000000e+00',
        '  %sm.eye = xor i1 ' + fpp + ', true',
        '  %sm.near = fcmp fast ogt float ' + depth + ', 0.000000e+00',
        '  %sm.g0 = and i1 %sm.stereo, %sm.part',
        '  %sm.g1 = and i1 %sm.g0, %sm.eye',
        '  %sm.go = and i1 %sm.g1, %sm.near',
        '  br i1 %sm.go, label %sm.body, label %sm.join',
        '',
        'sm.body:                                          ; preds = %' + join,
        '  %%sm.dims = call %s @dx.op.cbufferLoadLegacy.f32(i32 59, %%dx.types.Handle %s, i32 3)' % (F, b0),
        '  %%sm.w = extractvalue %s %%sm.dims, 0' % F,
        '  %%sm.h = extractvalue %s %%sm.dims, 1' % F,
        '  %sm.hw = fmul fast float %sm.w, 5.000000e-01',
        '  %%sm.eyerow = call %s @dx.op.cbufferLoadLegacy.i32(i32 59, %%dx.types.Handle %s, i32 %d)' % (I, b1, EYE_ROW),
        '  %%sm.eyeval = extractvalue %s %%sm.eyerow, %d' % (I, EYE_LANE),
        '  %sm.left = icmp eq i32 %sm.eyeval, 1',
        # the OTHER eye's world->clip
        '  %%sm.base = select i1 %%sm.left, i32 %d, i32 %d' % (FORWARD_ROWS[1], FORWARD_ROWS[0]),
    ] + rows + [
        '  %sm.iw = fdiv fast float 1.000000e+00, %sm.c3',
        '  %sm.nx = fmul fast float %sm.c0, %sm.iw',
        '  %sm.ny = fmul fast float %sm.c1, %sm.iw',
        '  %sm.nz = fmul fast float %sm.c2, %sm.iw',
        '  %sm.qw = fmul fast float %sm.hw, 5.000000e-01',
        '  %sm.qh = fmul fast float %sm.h, 5.000000e-01',
        '  %sm.nqh = fsub fast float -0.000000e+00, %sm.qh',
        '  %sm.ex = call float @dx.op.tertiary.f32(i32 46, float %sm.nx, float %sm.qw, float %sm.qw)',
        '  %sm.ey = call float @dx.op.tertiary.f32(i32 46, float %sm.ny, float %sm.nqh, float %sm.qh)',
        '  %sm.v0 = fcmp fast ogt float %sm.c3, 0.000000e+00',
        '  %sm.v1 = fcmp fast oge float %sm.ex, 0.000000e+00',
        '  %sm.v2 = fcmp fast olt float %sm.ex, %sm.hw',
        '  %sm.v3 = fcmp fast oge float %sm.ey, 0.000000e+00',
        '  %sm.v4 = fcmp fast olt float %sm.ey, %sm.h',
        '  %sm.v01 = and i1 %sm.v0, %sm.v1',
        '  %sm.v23 = and i1 %sm.v2, %sm.v3',
        '  %sm.v03 = and i1 %sm.v01, %sm.v23',
        '  %sm.inside = and i1 %sm.v03, %sm.v4',
        '  %sm.hw1 = fadd fast float %sm.hw, -1.000000e+00',
        '  %sm.h1 = fadd fast float %sm.h, -1.000000e+00',
        '  %sm.exa = call float @dx.op.binary.f32(i32 35, float %sm.ex, float 0.000000e+00)',
        '  %sm.exc = call float @dx.op.binary.f32(i32 36, float %sm.exa, float %sm.hw1)',
        '  %sm.eya = call float @dx.op.binary.f32(i32 35, float %sm.ey, float 0.000000e+00)',
        '  %sm.eyc = call float @dx.op.binary.f32(i32 36, float %sm.eya, float %sm.h1)',
        # the other eye's half: the right one for the left eye
        '  %sm.off = select i1 %sm.left, float %sm.hw, float 0.000000e+00',
        '  %sm.sx = fadd fast float %sm.exc, %sm.off',
        '  %sm.tx = fptoui float %sm.sx to i32',
        '  %sm.ty = fptoui float %sm.eyc to i32',
        # each test before the loads it saves: off the other eye's picture nothing is read, the other eye's
        # confidence first, its depth only where it found more, its colour only on the same surface
        '  br i1 %sm.inside, label %sm.cf, label %sm.join',
        '',
        'sm.cf:                                            ; preds = %sm.body',
        load('cl', t9),
        '  %sm.cq = extractvalue %dx.types.ResRet.f32 %sm.cl, 0',
        '  %sm.more = fcmp fast ogt float %sm.cq, ' + conf,
        '  br i1 %sm.more, label %sm.dz, label %sm.join',
        '',
        'sm.dz:                                            ; preds = %sm.cf',
        load('dl', t0),
        '  %sm.dq = extractvalue %dx.types.ResRet.f32 %sm.dl, 0',
        '  %sm.dd = fsub fast float %sm.dq, %sm.nz',
        '  %sm.ad = call float @dx.op.unary.f32(i32 6, float %sm.dd)',
        '  %%sm.lim = fmul fast float %%sm.nz, %s' % lit(TOLERANCE),
        '  %sm.same = fcmp fast olt float %sm.ad, %sm.lim',
        '  br i1 %sm.same, label %sm.mix, label %sm.join',
        '',
        'sm.mix:                                           ; preds = %sm.dz',
        load('ql', t8),
        '  %sm.q0 = extractvalue %dx.types.ResRet.f32 %sm.ql, 0',
        '  %sm.q1 = extractvalue %dx.types.ResRet.f32 %sm.ql, 1',
        '  %sm.q2 = extractvalue %dx.types.ResRet.f32 %sm.ql, 2',
        '  %sm.gain = fsub fast float %sm.cq, ' + conf,
        '  %%sm.ws = fmul fast float %%sm.gain, %s' % lit(STRENGTH),
        '  %sm.wt = call float @dx.op.unary.f32(i32 7, float %sm.ws)',
        '  %sm.has = fcmp fast ogt float %sm.wt, 0.000000e+00',
        '  %sm.fc = call float @dx.op.tertiary.f32(i32 46, float %sm.wt, float %sm.gain, float ' + conf + ')',
        '  %sm.keep = fsub fast float 1.000000e+00, %sm.wt',
        '  %sm.ao = fmul fast float %sm.keep, ' + conf,
        '  %sm.bq = fmul fast float %sm.wt, %sm.cq',
        '  %sm.ic = fdiv fast float 1.000000e+00, %sm.fc',
    ]
    for comp, name in enumerate('rgb'):
        body += [
            '  %%sm.p%s = fmul fast float %%sm.ao, %s' % (name, own[comp]),
            '  %%sm.s%s = call float @dx.op.tertiary.f32(i32 46, float %%sm.bq, float %%sm.q%d, float %%sm.p%s)' % (name, comp, name),
            '  %%sm.u%s = fmul fast float %%sm.s%s, %%sm.ic' % (name, name),
            '  %%sm.m%s = select i1 %%sm.has, float %%sm.u%s, float %s' % (name, name, own[comp]),
        ]
    # the pixel keeps its own result on every edge but the mix
    keep = lambda value: '[ %s, %%%s ], [ %s, %%sm.body ], [ %s, %%sm.cf ], [ %s, %%sm.dz ]' % ((value, join) + (value,) * 3)
    body += [
        '  %sm.mc = select i1 %sm.has, float %sm.fc, float ' + conf,
        '  br label %sm.join',
        '',
        'sm.join:                                          ; preds = %sm.mix, %sm.dz, %sm.cf, %sm.body, %' + join,
        '  %%sm.c = phi float %s, [ %%sm.mc, %%sm.mix ]' % keep(conf),
    ] + ['  %%sm.%s = phi float %s, [ %%sm.m%s, %%sm.mix ]' % (name, keep(own[comp]), name)
         for comp, name in enumerate('rgb')]
    return ir[:cut] + '\n'.join(body) + '\n' + tail


def eye_view(ir, per_eye_dispatch=False):
    """The direction to the viewer from the pixel's own eye (2026-11-02: puddles seen from above reflected the
    probe painted onto their surface in both eyes; measured at the road's disparity, SSR and RT off).

    The ambient pass builds its view direction normalize(b12 row 0 - P), P the pixel's world position from its
    eye's inverse -- and b12 row 0 is ONE position for both eyes: the engine's stereo centre (the same shader picks
    it over the eye's b1 row 36 for a distance when b0 row 32.x != 0). Both eyes then reflect the same direction at
    a surface point, so the probe's reflection (all of it where the SSR missed: looking down, the rays leave the
    picture) sits on the surface instead of behind it. In the stereo branch the twin takes b1 row 36 instead, the
    eye this draw is for (one draw per eye); the mono branch keeps row 0.

    per_eye_dispatch: the tiled light pass (LIGHT_PASS), one dispatch per eye that skips the other eye's half when
    b1 row 53.x is 1 or 2. Its specular takes the same centre origin (a metal trim's highlight painted on in both
    eyes); there the eye's row 36 applies when b0 row 32.x != 0 and the kind is an eye, tested where it is used."""
    b0, b1, b12 = (handle(ir, 2, r) for r in (0, 1, 12))
    if per_eye_dispatch:
        mono = None
    else:
        entry = ir[:ir.index('\n; <label>:')]
        flag_load = one(r'(?m)^  (%\d+) = call ' + re.escape(I) + r' @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' +
                        re.escape(b0) + r', i32 32\)', entry, 'stereo flag load in the entry block')
        mono = one(r'(?m)^  (%\d+) = icmp eq i32 ' + re.escape(extract(ir, flag_load, 0, I)) + ', 0$', entry, 'mono test')
    # The view origin: the b12 row 0 load whose xyz are subtracted from something (the first one; a later one,
    # inside the stereo branch, is the centre's distance and stays).
    load = re.search(r'(?m)^  (%\d+) = call ' + re.escape(F) + r' @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle ' +
                     re.escape(b12) + r', i32 0\)', ir)
    if not load:
        raise ValueError('b12 row 0 is not read')
    origin = [extract(ir, load.group(1), c, F) for c in range(3)]
    last = re.search(r'(?m)^  ' + re.escape(origin[2]) + r' = .*$', ir)
    uses = 0
    for value in origin:
        if not re.search(r'(?m)^  %\d+ = fsub fast float ' + re.escape(value) + r', %\d+$', ir):
            raise ValueError('b12 row 0 is not used as an origin (%s)' % value)
    insert = ['  %%ev.row = call %s @dx.op.cbufferLoadLegacy.f32(i32 59, %%dx.types.Handle %s, i32 36)' % (F, b1)]
    if mono is None:
        insert += [
            '  %%ev.flag = call %s @dx.op.cbufferLoadLegacy.i32(i32 59, %%dx.types.Handle %s, i32 32)' % (I, b0),
            '  %%ev.flagx = extractvalue %s %%ev.flag, 0' % I,
            '  %%ev.kind = call %s @dx.op.cbufferLoadLegacy.i32(i32 59, %%dx.types.Handle %s, i32 %d)' % (I, b1, EYE_ROW),
            '  %%ev.kindx = extractvalue %s %%ev.kind, %d' % (I, EYE_LANE),
            '  %ev.two = icmp ne i32 %ev.flagx, 0',
            '  %ev.eye = icmp ne i32 %ev.kindx, 0',
            '  %ev.stereo = and i1 %ev.two, %ev.eye',
        ]
    else:
        insert += ['  %ev.stereo = xor i1 ' + mono + ', true']
    for c, value in enumerate(origin):
        insert += ['  %%ev.e%d = extractvalue %s %%ev.row, %d' % (c, F, c),
                   '  %%ev.o%d = select i1 %%ev.stereo, float %%ev.e%d, float %s' % (c, c, value)]
    head, tail = ir[:last.end()], ir[last.end():]
    for c, value in enumerate(origin):
        tail, n = re.subn(re.escape(value) + r'\b', '%%ev.o%d' % c, tail)
        uses += n
    if not uses:
        raise ValueError('b12 row 0 has no uses after its load')
    return head + '\n' + '\n'.join(insert) + tail


def _renumber_unnamed(ir):
    """Renumber unnamed LLVM SSA values and labels sequentially after IR deletion/rewriting."""
    start, end = ham.function_body(ir)
    body = ir[start:end]
    lines = body.splitlines()
    old_to_new = {'0': '0'}
    nxt = 1
    for line in lines:
        m = re.match(r'^; <label>:(\d+)', line)
        if m:
            old_to_new[m.group(1)] = str(nxt)
            nxt += 1
            continue
        m = re.match(r'^  %(\d+) = ', line)
        if m:
            old_to_new[m.group(1)] = str(nxt)
            nxt += 1
    def repl(m):
        return '%' + old_to_new.get(m.group(1), m.group(1))
    out = []
    for line in lines:
        m = re.match(r'^(; <label>:)(\d+)(.*)$', line)
        if m:
            out.append(m.group(1) + old_to_new.get(m.group(2), m.group(2)) + re.sub(r'(?<![\w.])%(\d+)\b', repl, m.group(3)))
        else:
            out.append(re.sub(r'(?<![\w.])%(\d+)\b', repl, line))
    return ir[:start] + '\n'.join(out) + ir[end:]


def _parse_blocks(ir):
    start, end = ham.function_body(ir)
    body = ir[start:end]
    blocks = []
    cur_lbl = '0'
    cur_lines = []
    for line in body.splitlines():
        m = re.match(r'^; <label>:(\d+)', line)
        m2 = re.match(r'^([A-Za-z_.$][\w.$]*):', line) if not m else None
        if m:
            blocks.append([cur_lbl, cur_lines])
            cur_lbl = m.group(1)
            cur_lines = [line]
        elif m2:
            blocks.append([cur_lbl, cur_lines])
            cur_lbl = m2.group(1)
            cur_lines = [line]
        else:
            cur_lines.append(line)
    blocks.append([cur_lbl, cur_lines])
    return start, end, blocks


def _replace_terminator(ls, new_term):
    for k in range(len(ls) - 1, -1, -1):
        if ls[k].strip():
            ls[k] = new_term
            return
    raise ValueError('empty block has no terminator')


def _ensure_wave_any_true(ir):
    if 'declare i1 @dx.op.waveAnyTrue(' in ir:
        return ir
    m = re.search(r'(?m)^declare [^\n]*@dx\.op\.(?:waveReadLaneFirst|storeOutput)[^\n]+(#\d+)$', ir)
    attr = m.group(1) if m else '#1'
    anchor = 'declare void @dx.op.storeOutput.f32'
    pos = ir.index(anchor)
    return ir[:pos] + f'declare i1 @dx.op.waveAnyTrue(i32, i1) {attr}\n\n' + ir[pos:]


def _sub_vars(text, mapping):
    if not mapping:
        return text
    pat = re.compile('(?:' + '|'.join(re.escape(k) for k in sorted(mapping, key=len, reverse=True)) + r')(?![\w.])')
    return pat.sub(lambda m: mapping[m.group(0)], text)


def _find_mono_world_view(ir):
    """Locate the entry mono test, the unified world_pos_1 (%504..%506), fpp flag (%297), and view_dir_1."""
    b0, b12 = handle(ir, 2, 0), handle(ir, 2, 12)
    entry = ir[:ir.index('\n; <label>:')]
    flag_load = one(r'(?m)^  (%\d+) = call ' + re.escape(I) + r' @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle ' +
                    re.escape(b0) + r', i32 32\)', entry, 'stereo flag load')
    flag = extract(ir, flag_load, 0, I)
    mono = one(r'(?m)^  (%\d+) = icmp eq i32 ' + re.escape(flag) + r', 0$', entry, 'mono test')
    mono_start = ir.index(re.search(r'(?m)^  %\d+ = call ' + re.escape(F) + r' @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, '
                                    r'%dx\.types\.Handle ' + re.escape(b12) + r', i32 69\)', ir).group(0))
    divs = re.findall(r'(?m)^  (%\d+) = fdiv fast float %\d+, (%\d+)$', ir[mono_start:])[:3]
    if len(divs) != 3 or len({w for _, w in divs}) != 1:
        raise ValueError('world_pos_1 mono fdivs not found')
    world, fpp = [], None
    for value, _ in divs:
        m = re.search(r'(?m)^  (%\d+) = phi float \[ (%\d+), %\d+ \], \[ ' + re.escape(value) + r', %\d+ \]$', ir)
        if not m:
            raise ValueError('world_pos_1 phi not found for ' + value)
        world.append(m.group(1))
        stereo_v = m.group(2)
        m_fpp = re.search(r'(?m)^  ' + re.escape(stereo_v) + r' = select i1 (%\d+), float %\d+, float %\d+$', ir)
        if not m_fpp:
            raise ValueError('fpp select not found for ' + stereo_v)
        if fpp not in (None, m_fpp.group(1)):
            raise ValueError('inconsistent fpp flags')
        fpp = m_fpp.group(1)
    # view_dir_1 right after world_pos_1: 3 fsub (%ev.o0..2 - world[0..2]) -> dot3 -> rsqrt -> 3 fmul
    mv = re.search(
        r'(?m)^  (%\d+) = fsub fast float %ev\.o0, ' + re.escape(world[0]) + r'\n'
        r'  (%\d+) = fsub fast float %ev\.o1, ' + re.escape(world[1]) + r'\n'
        r'  (%\d+) = fsub fast float %ev\.o2, ' + re.escape(world[2]) + r'\n'
        r'  (%\d+) = call float @dx\.op\.dot3\.f32\(i32 55, float \1, float \2, float \3, float \1, float \2, float \3\)[^\n]*\n'
        r'  (%\d+) = call float @dx\.op\.unary\.f32\(i32 25, float \4\)[^\n]*\n'
        r'  (%\d+) = fmul fast float \1, \5\n'
        r'  (%\d+) = fmul fast float \2, \5\n'
        r'  (%\d+) = fmul fast float \3, \5$', ir)
    if not mv:
        raise ValueError('view_dir_1 not found')
    view = [mv.group(6), mv.group(7), mv.group(8)]
    return mono, world, fpp, view


def unify_stereo_mono(ir):
    """Unify the duplicate ~1800-line Stereo and Mono shading bodies and drop redundant world_pos_2 / view_dir_2.
    Asserts 0 structural diffs between the Stereo and Mono shading bodies so Mono/VRCAM stays 100% bit-exact."""
    mono, world1, _, view1 = _find_mono_world_view(ir)
    start, end, blocks = _parse_blocks(ir)
    bidx = {lbl: i for i, (lbl, _) in enumerate(blocks)}
    mono_brs = []
    for lbl, ls in blocks:
        for l in ls:
            m = re.match(r'^  br i1 ' + re.escape(mono) + r', label %(\d+), label %(\d+)', l)
            if m:
                mono_brs.append((lbl, m.group(1), m.group(2)))
    if len(mono_brs) < 3:
        raise ValueError('expected >= 3 mono branches, found %d' % len(mono_brs))
    split_lbl, mo_lbl, st_lbl = mono_brs[-1]
    st_i, mo_i = bidx[st_lbl], bidx[mo_lbl]
    st_set = {blocks[i][0] for i in range(st_i, mo_i)}
    jn_i = None
    for i in range(mo_i + 1, len(blocks)):
        txt = '\n'.join(blocks[i][1])
        if any(f', %{s} ]' in txt for s in st_set):
            jn_i = i
            break
    if jn_i is None:
        raise ValueError('stereo/mono join block not found')
    st_txt = '\n'.join('\n'.join(ls) for _, ls in blocks[st_i:mo_i])
    mo_txt = '\n'.join('\n'.join(ls) for _, ls in blocks[mo_i:jn_i])
    m_sv = re.search(
        r'(?m)^  (%\d+) = select i1 %\d+, float %\d+, float %\d+\n'
        r'  (%\d+) = select i1 %\d+, float %\d+, float %\d+\n'
        r'  (%\d+) = select i1 %\d+, float %\d+, float %\d+\n'
        r'  (%\d+) = fsub fast float %ev\.o0, \1\n'
        r'  (%\d+) = fsub fast float %ev\.o1, \2\n'
        r'  (%\d+) = fsub fast float %ev\.o2, \3\n'
        r'  (%\d+) = call float @dx\.op\.dot3\.f32\(i32 55, float \4, float \5, float \6, float \4, float \5, float \6\)[^\n]*\n'
        r'  (%\d+) = call float @dx\.op\.unary\.f32\(i32 25, float \7\)[^\n]*\n'
        r'  (%\d+) = fmul fast float \4, \8\n'
        r'  (%\d+) = fmul fast float \5, \8\n'
        r'  (%\d+) = fmul fast float \6, \8$', st_txt)
    m_mv = re.search(
        r'(?m)^  (%\d+) = fdiv fast float %\d+, (%\d+)\n'
        r'  (%\d+) = fdiv fast float %\d+, \2\n'
        r'  (%\d+) = fdiv fast float %\d+, \2\n'
        r'  (%\d+) = fsub fast float %ev\.o0, \1\n'
        r'  (%\d+) = fsub fast float %ev\.o1, \3\n'
        r'  (%\d+) = fsub fast float %ev\.o2, \4\n'
        r'  (%\d+) = call float @dx\.op\.dot3\.f32\(i32 55, float \5, float \6, float \7, float \5, float \6, float \7\)[^\n]*\n'
        r'  (%\d+) = call float @dx\.op\.unary\.f32\(i32 25, float \8\)[^\n]*\n'
        r'  (%\d+) = fmul fast float \5, \9\n'
        r'  (%\d+) = fmul fast float \6, \9\n'
        r'  (%\d+) = fmul fast float \7, \9$', mo_txt)
    if not m_sv or not m_mv:
        raise ValueError('duplicate world_pos_2 / view_dir_2 not matched')

    st_w2 = [m_sv.group(1), m_sv.group(2), m_sv.group(3)]
    st_v2 = [m_sv.group(9), m_sv.group(10), m_sv.group(11)]
    mo_w2 = [m_mv.group(1), m_mv.group(3), m_mv.group(4)]
    mo_v2 = [m_mv.group(10), m_mv.group(11), m_mv.group(12)]
    cutoff = int(st_lbl)

    def _norm(text, wv, vv):
        mp = {v: f'%W{i}' for i, v in enumerate(wv)}
        mp.update({v: f'%V{i}' for i, v in enumerate(vv)})
        nxt = [0]
        def rep(m):
            t = m.group(0)
            if t in mp:
                return mp[t]
            if int(t[1:]) < cutoff:
                return t
            mp[t] = f'%L{nxt[0]}'
            nxt[0] += 1
            return mp[t]
        out = []
        for l in text.splitlines():
            s = re.sub(r';.*$', '', l).strip()
            if s:
                out.append(re.sub(r'(?<![\w.])%\d+\b', rep, s))
        return out

    na, nb = _norm(st_txt[m_sv.end():], st_w2, st_v2), _norm(mo_txt[m_mv.end():], mo_w2, mo_v2)
    if na != nb:
        raise ValueError('stereo and mono shading bodies differ (%d vs %d ops)' % (len(na), len(nb)))

    # Identify the stereo block containing m_sv.end() and verify no other pre-body stereo defs leak into the body.
    pre_txt = st_txt[:m_sv.end()]
    body_txt = st_txt[m_sv.end():].lstrip('\n')
    pre_labels = re.findall(r'(?m)^; <label>:(\d+)', pre_txt)
    body_start_lbl = pre_labels[-1]
    pre_defs = set(re.findall(r'(?m)^  (%\d+) = ', pre_txt)) - set(st_w2) - set(st_v2)
    body_uses = set(re.findall(r'(?<![\w.])%\d+\b', body_txt))
    leaked = pre_defs & body_uses
    if leaked:
        raise ValueError('pre-body stereo defs leaked into unified body: %s' % sorted(leaked)[:5])

    # Rewrite unified body: world_pos_2 -> world1, view_dir_2 -> view1, pred %body_start_lbl -> %unify.body
    vmap = dict(zip(st_w2 + st_v2, world1 + view1))
    unified = _sub_vars(body_txt, vmap)
    unified = re.sub(r', %' + re.escape(body_start_lbl) + r' \]', ', %unify.body ]', unified)

    # Update split block branch -> br label %unify.body
    sp_lines = blocks[bidx[split_lbl]][1]
    _replace_terminator(sp_lines, '  br label %unify.body')

    # Simplify join block PHIs: drop the removed mono incoming edge and forward the single stereo value
    jn_lbl, jn_lines = blocks[jn_i]
    mo_set = {blocks[i][0] for i in range(mo_i, jn_i)}
    phi_fwd = {}
    new_jn_lines = []
    for l in jn_lines:
        m_phi = re.match(r'^  (%\d+) = phi ([\w.]+) \[ ([^,]+), %(\d+) \], \[ ([^,]+), %(\d+) \]$', l)
        if m_phi:
            dst, _, v1, b1, v2, b2 = m_phi.groups()
            if b2 in mo_set and b1 in st_set:
                phi_fwd[dst] = vmap.get(v1, v1)
                continue
            elif b1 in mo_set and b2 in st_set:
                phi_fwd[dst] = vmap.get(v2, v2)
                continue
        new_jn_lines.append(l)
    blocks[jn_i][1] = new_jn_lines

    before = '\n'.join('\n'.join(ls) for _, ls in blocks[:st_i])
    after = '\n'.join('\n'.join(ls) for _, ls in blocks[jn_i:])
    if phi_fwd:
        after = _sub_vars(after, phi_fwd)
    return ir[:start] + before + '\n\nunify.body:\n' + unified + '\n' + after + ir[end:]


def branch_fpp_world_pos(ir):
    """In stereo world_pos_1, branch on %fpp so non-FPP pixels (~95% of screen) skip the FPP inverse matrix."""
    _, world1, fpp, _ = _find_mono_world_view(ir)
    start, end, blocks = _parse_blocks(ir)
    bidx = {lbl: i for i, (lbl, _) in enumerate(blocks)}
    b1, b12 = handle(ir, 2, 1), handle(ir, 2, 12)
    # Find the stereo world_pos header block (loads b1[53].y -> icmp eq 1 -> br to fpp_l / fpp_r)
    hdr_i = None
    for i, (lbl, ls) in enumerate(blocks):
        txt = '\n'.join(ls)
        m = re.search(
            r'(?m)^  %\d+ = call ' + re.escape(I) + r' @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle '
            + re.escape(b1) + r', i32 ' + str(EYE_ROW) + r'\)[^\n]*\n'
            r'  (%\d+) = extractvalue ' + re.escape(I) + r' %\d+, ' + str(EYE_LANE) + r'\n'
            r'(?:  %\d+ = uitofp [^\n]+\n){2}'
            r'  (%\d+) = icmp eq i32 \1, 1\n'
            r'  br i1 \2, label %(\d+), label %(\d+)$', txt)
        if m:
            hdr_i, eye_eq, fpp_l, fpp_r = i, m.group(2), m.group(3), m.group(4)
            break
    if hdr_i is None:
        raise ValueError('stereo world_pos_1 header not found')
    # Find fpp_join (ends in 3 fdivs + br i1 %eye_eq, label %eye_l, label %eye_r)
    fpp_jn_i = None
    for i in range(hdr_i + 1, min(hdr_i + 8, len(blocks))):
        txt = '\n'.join(blocks[i][1])
        m = re.search(
            r'(?m)^  (%\d+) = fdiv fast float %\d+, (%\d+)\n'
            r'  (%\d+) = fdiv fast float %\d+, \2\n'
            r'  (%\d+) = fdiv fast float %\d+, \2\n'
            r'  br i1 ' + re.escape(eye_eq) + r', label %(\d+), label %(\d+)$', txt)
        if m:
            fpp_jn_i = i
            fpp_xyz = [m.group(1), m.group(3), m.group(4)]
            eye_l, eye_r = m.group(5), m.group(6)
            break
    if fpp_jn_i is None:
        raise ValueError('fpp_join not found')
    # Find eye_join (ends in 3 fdivs + 3 select i1 %fpp, fpp_xyz, eye_xyz + br label %wp_join)
    eye_jn_i = None
    for i in range(fpp_jn_i + 1, min(fpp_jn_i + 8, len(blocks))):
        txt = '\n'.join(blocks[i][1])
        m = re.search(
            r'(?m)^  (%\d+) = fdiv fast float %\d+, (%\d+)\n'
            r'  (%\d+) = fdiv fast float %\d+, \2\n'
            r'  (%\d+) = fdiv fast float %\d+, \2\n'
            r'  (%\d+) = select i1 ' + re.escape(fpp) + r', float ' + re.escape(fpp_xyz[0]) + r', float \1\n'
            r'  (%\d+) = select i1 ' + re.escape(fpp) + r', float ' + re.escape(fpp_xyz[1]) + r', float \3\n'
            r'  (%\d+) = select i1 ' + re.escape(fpp) + r', float ' + re.escape(fpp_xyz[2]) + r', float \4\n'
            r'  br label %(\d+)$', txt)
        if m:
            eye_jn_i = i
            eye_xyz = [m.group(1), m.group(3), m.group(4)]
            sel_xyz = [m.group(5), m.group(6), m.group(7)]
            wp_jn_lbl = m.group(8)
            break
    if eye_jn_i is None:
        raise ValueError('eye_join not found')
    fpp_jn_lbl = blocks[fpp_jn_i][0]
    eye_jn_lbl = blocks[eye_jn_i][0]
    hdr_lbl = blocks[hdr_i][0]
    # Warp-uniform waveAnyTrue guard on FPP and Eye inverse matrices (zero branch divergence, ~95% warps skip FPP).
    _replace_terminator(blocks[hdr_i][1], '\n'.join([
        f'  %wp.anyf = call i1 @dx.op.waveAnyTrue(i32 113, i1 {fpp})',
        '  br i1 %wp.anyf, label %wp.fpp, label %wp.fppj',
        '',
        'wp.fpp:',
        f'  br i1 {eye_eq}, label %{fpp_l}, label %{fpp_r}',
    ]))
    _replace_terminator(blocks[fpp_jn_i][1], '\n'.join([
        '  br label %wp.fppj',
        '',
        'wp.fppj:',
        f'  %wp.fx = phi float [ {fpp_xyz[0]}, %{fpp_jn_lbl} ], [ 0.000000e+00, %{hdr_lbl} ]',
        f'  %wp.fy = phi float [ {fpp_xyz[1]}, %{fpp_jn_lbl} ], [ 0.000000e+00, %{hdr_lbl} ]',
        f'  %wp.fz = phi float [ {fpp_xyz[2]}, %{fpp_jn_lbl} ], [ 0.000000e+00, %{hdr_lbl} ]',
        f'  %wp.nfpp = xor i1 {fpp}, true',
        '  %wp.anye = call i1 @dx.op.waveAnyTrue(i32 113, i1 %wp.nfpp)',
        '  br i1 %wp.anye, label %wp.eye, label %wp.eyej',
        '',
        'wp.eye:',
        f'  br i1 {eye_eq}, label %{eye_l}, label %{eye_r}',
    ]))
    blocks[eye_jn_i][1] = [l for l in blocks[eye_jn_i][1] if not any(l.startswith(f'  {s} = select ') for s in sel_xyz)]
    _replace_terminator(blocks[eye_jn_i][1], '\n'.join([
        '  br label %wp.eyej',
        '',
        'wp.eyej:',
        f'  %wp.ex = phi float [ {eye_xyz[0]}, %{eye_jn_lbl} ], [ 0.000000e+00, %wp.fppj ]',
        f'  %wp.ey = phi float [ {eye_xyz[1]}, %{eye_jn_lbl} ], [ 0.000000e+00, %wp.fppj ]',
        f'  %wp.ez = phi float [ {eye_xyz[2]}, %{eye_jn_lbl} ], [ 0.000000e+00, %wp.fppj ]',
        f'  {sel_xyz[0]} = select i1 {fpp}, float %wp.fx, float %wp.ex',
        f'  {sel_xyz[1]} = select i1 {fpp}, float %wp.fy, float %wp.ey',
        f'  {sel_xyz[2]} = select i1 {fpp}, float %wp.fz, float %wp.ez',
        f'  br label %{wp_jn_lbl}',
    ]))
    wj_i = bidx[wp_jn_lbl]
    for k in range(len(blocks[wj_i][1])):
        blocks[wj_i][1][k] = blocks[wj_i][1][k].replace(f', %{eye_jn_lbl} ]', ', %wp.eyej ]')
    return _ensure_wave_any_true(ir[:start] + '\n'.join('\n'.join(ls) for _, ls in blocks) + ir[end:])


def early_sky_exit(ir):
    """Move sky check ((t14.y & 31) == 17) immediately after entry b0[32].x == 0 (preserving ham_es anchor)
    and place t0 depth load at the very top of sky.ok so sky & HAM2 corners skip t0 + 5 GBuffer loads while
    non-sky pixels (~95% of screen) still hide 100% of t0 memory latency behind GBuffer unpacking."""
    t0, t14 = handle(ir, 0, 0), handle(ir, 0, 14)
    b0 = handle(ir, 2, 0)
    entry_end = ir.index('\n; <label>:')
    entry = ir[:entry_end]
    m_t0 = re.search(
        r'(?m)^(  (%\d+) = call %dx\.types\.ResRet\.f32 @dx\.op\.textureLoad\.f32\(i32 66, %dx\.types\.Handle '
        + re.escape(t0) + r', i32 0, i32 (%\d+), i32 (%\d+), i32 undef, i32 undef, i32 undef, i32 undef\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.ResRet\.f32 \2, 0\n)', entry)
    if not m_t0:
        raise ValueError('entry t0 depth load not found')
    t0_block, t0_ld, px, py, depth_v = m_t0.group(1), m_t0.group(2), m_t0.group(3), m_t0.group(4), m_t0.group(5)
    m_mode = re.search(
        r'(?m)^  %\d+ = call ' + re.escape(I) + r' @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle '
        + re.escape(b0) + r', i32 32\)[^\n]*\n'
        r'  (%\d+) = extractvalue ' + re.escape(I) + r' %\d+, 0\n'
        r'  (%\d+) = icmp eq i32 \1, 0\n'
        r'  br i1 \2, label %(\d+), label %(\d+)$', entry)
    if not m_mode:
        raise ValueError('entry mono mode branch not found')
    mono, lbl_61, lbl_51 = m_mode.group(2), m_mode.group(3), m_mode.group(4)

    # Find t14 load and mat_id extraction
    m_t14 = re.search(
        r'(?m)^  (%\d+) = call %dx\.types\.ResRet\.i32 @dx\.op\.textureLoad\.i32\(i32 66, %dx\.types\.Handle '
        + re.escape(t14) + r', i32 0, i32 ' + re.escape(px) + r', i32 ' + re.escape(py) + r', i32 undef[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.ResRet\.i32 \1, 1\n', ir)
    if not m_t14:
        raise ValueError('t14 load not found')
    t14_ld, t14_y = m_t14.group(1), m_t14.group(2)
    m_mid = re.search(r'(?m)^  (%\d+) = and i32 ' + re.escape(t14_y) + r', 31\n', ir)
    if not m_mid:
        raise ValueError('t14 mat_id mask not found')
    mat_id = m_mid.group(1)
    m_sky = re.search(
        r'(?m)^  (%\d+) = icmp eq i32 ' + re.escape(mat_id) + r', 17\n'
        r'  br i1 \1, label %(\d+), label %(\d+)$', ir)
    if not m_sky:
        raise ValueError('late sky branch not found')
    lbl_ret, lbl_nonsky = m_sky.group(2), m_sky.group(3)
    if not re.search(r'(?m)^; <label>:' + re.escape(lbl_ret) + r'[^\n]*\n  ret void$', ir):
        raise ValueError('sky exit target %s is not bare ret void' % lbl_ret)

    # 1. Remove t0 load from entry; place it immediately at the top of sky.ok (maximum latency hiding for non-sky!)
    ir = ir[:m_t0.start()] + ir[m_t0.end():]
    # 2. Insert sky check right after `%mono = icmp eq ...` (before the first branch)
    old_br = f'  br i1 {mono}, label %{lbl_61}, label %{lbl_51}'
    sky_gate = '\n'.join([
        f'  %sky.ld = call %dx.types.ResRet.i32 @dx.op.textureLoad.i32(i32 66, %dx.types.Handle {t14}, i32 0, i32 {px}, i32 {py}, i32 undef, i32 undef, i32 undef, i32 undef)',
        '  %sky.y = extractvalue %dx.types.ResRet.i32 %sky.ld, 1',
        '  %sky.id = and i32 %sky.y, 31',
        '  %sky.is = icmp eq i32 %sky.id, 17',
        f'  br i1 %sky.is, label %{lbl_ret}, label %sky.ok',
        '',
        'sky.ok:',
        t0_block.rstrip('\n'),
        old_br,
    ])
    ir = ir.replace(old_br, sky_gate, 1)
    # 3. Update PHIs in lbl_61 that referenced %0 -> %sky.ok
    m_61 = re.search(r'(?m)^; <label>:' + re.escape(lbl_61) + r'[^\n]*\n((?:  %\d+ = phi [^\n]+\n)+)', ir)
    if m_61:
        fixed_phis = m_61.group(1).replace(', %0 ]', ', %sky.ok ]')
        ir = ir[:m_61.start(1)] + fixed_phis + ir[m_61.end(1):]
    # 4. Remove old t14 load & mat_id mask, forward uses to %sky.y / %sky.id
    ir = ir.replace(m_t14.group(0), '', 1)
    ir = ir.replace(m_mid.group(0), '', 1)
    ir = ir.replace(m_sky.group(0), f'  br label %{lbl_nonsky}', 1)
    ir = _sub_vars(ir, {t14_y: '%sky.y', mat_id: '%sky.id'})
    return ir


def hoist_t9_to_sky_ok(ir):
    """Hoist own-eye SSR confidence load (t9) to the top of sky.ok: alongside t0 depth load so t9's
    ~300-400c memory latency hides behind 400+ instructions of GBuffer unpacking + world_pos before
    the `conf > 0` branch (zero stall on non-sky pixels; sky and HAM2 corners still skip t9)."""
    if not re.search(r'(?m)^  %\d+ = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 0, i32 \d+, i32 9, i1 false\)', ir):
        return ir
    t9 = handle(ir, 0, 9)
    m_t9 = re.search(
        r'(?m)^(  (%\d+) = call %dx\.types\.ResRet\.f32 @dx\.op\.textureLoad\.f32\(i32 66, %dx\.types\.Handle '
        + re.escape(t9) + r', i32 0, i32 (%\d+), i32 (%\d+), i32 undef[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.ResRet\.f32 \2, 0\n)', ir)
    if not m_t9 or '\nsky.ok:\n' not in ir:
        return ir
    t9_block = m_t9.group(1)
    ir = ir[:m_t9.start()] + ir[m_t9.end():]
    ir = ir.replace('\nsky.ok:\n', '\nsky.ok:\n' + t9_block, 1)
    return ir


def merge_split_prefetch(ir):
    """Two-phase latency-hidden cross-eye SSR merge (100% lossless, zero roughness cutoff):
    - Phase 1 (at %585, BEFORE the 1,500-instruction 32-probe loop): project world_pos to the other eye
      using static cb12 loads, drop redundant post-bounds clamps, and issue ONLY `textureLoad(t9, sm.tx, sm.ty)`
      without reading or branching on its result yet. Both own t8 and cross-eye t9 fly in parallel across the
      entire 32-probe loop (0-cycle stall!). Only 3 scalars (sm.cq, sm.nz, sm.xy) cross the loop.
    - Phase 2 (at the single SSR composite site ~1,500 instructions later, AFTER probe/GBuffer VGPRs are dead):
      check already-resident `sm.cq > conf`, and only for the ~1-2% of pixels where the other eye found more,
      load other-eye t0 depth + t8 colour and blend."""
    t0, t8, t9 = (handle(ir, 0, r) for r in (0, 8, 9))
    b0, b1, b12 = (handle(ir, 2, r) for r in (0, 1, 12))
    for row in INVERSE_ROWS:
        if not re.search(r'(?m)^  %\d+ = call ' + re.escape(F) + r' @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle '
                         + re.escape(b12) + r', i32 %d\)' % row, ir):
            raise ValueError('b12 row %d not read' % row)
    mono, world, fpp, _ = _find_mono_world_view(ir)
    m_d = re.search(r'(?m)^  (%\d+) = call %dx\.types\.ResRet\.f32 @dx\.op\.textureLoad\.f32\(i32 66, %dx\.types\.Handle '
                    + re.escape(t0) + r', i32 0, i32 (%\d+), i32 (%\d+), i32 undef[^\n]*\n  (%\d+) = extractvalue %dx\.types\.ResRet\.f32 \1, 0$', ir)
    if not m_d:
        raise ValueError('t0 depth load not found')
    px, py, depth = m_d.group(2), m_d.group(3), m_d.group(4)
    conf_load, cx, cy = texture_load(ir, t9, 'SSR confidence load')
    if (cx, cy) != (px, py):
        raise ValueError('t9 and t0 read different pixels')
    conf = extract(ir, conf_load, 0)
    test = one(r'(?m)^  (%\d+) = fcmp fast ogt float ' + re.escape(conf) + r', 0\.000000e\+00$', ir, 'confidence test')
    colour_block, join = one(r'(?m)^  br i1 ' + re.escape(test) + r', label %(\d+), label %(\d+)', ir, 'colour branch')
    colour_load, _, _ = texture_load(ir, t8, 'SSR colour load')
    own = []
    for comp in range(3):
        val = extract(ir, colour_load, comp)
        own.append(one(r'(?m)^  (%\d+) = phi float \[ ' + re.escape(val) + ', %' + colour_block +
                       r' \], \[ 0\.000000e\+00, %\d+ \]$', ir, 'colour phi %d' % comp))
    head = re.search(r'(?m)^; <label>:' + join + r'[^\n]*\n((?:  %\d+ = phi [^\n]+\n)+)', ir)
    if not head:
        raise ValueError('join block %s has no phis' % join)
    cut1 = head.end()

    # Find the single SSR composite site (first use of own[0] or conf after join's PHIs; always after waveReadLaneFirst)
    after_join = ir[cut1:]
    m_use = re.search(r'(?m)^  %\d+ = [^\n]*(?:' + re.escape(own[0]) + r'|' + re.escape(conf) + r')(?![\w.])', after_join)
    if not m_use:
        raise ValueError('SSR composite site not found after join %s' % join)
    cut2 = cut1 + m_use.start()
    mid_region = ir[cut1:cut2]
    tail_region = ir[cut2:]

    # Identify predecessor block of Phase 2 (for PHIs and downstream edge updates)
    p2_lbls = re.findall(r'(?m)^(?:; <label>:(\d+)|([A-Za-z_.$][\w.$]*):)', ir[:cut2])
    p2_blk = p2_lbls[-1][0] or p2_lbls[-1][1]

    # Update pred references in mid_region (%join -> %sm.p1.join) and tail_region (%p2_blk -> %sm.join)
    mid_region = re.sub(r', %' + join + r' \]', ', %sm.p1.join ]', mid_region)
    tail_region = re.sub(r', %' + re.escape(p2_blk) + r' \]', ', %sm.join ]', tail_region)
    tail_region = _sub_vars(tail_region, dict(zip([conf] + own, ['%sm.c', '%sm.r', '%sm.g', '%sm.b'])))

    lit = ham.lit
    def _mat_block(lbl, base_row, pfx):
        ls = [f'{lbl}:']
        for k in range(4):
            ls.append(f'  %{pfx}m{k} = call {F} @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {b12}, i32 {base_row + k})')
            ls += [f'  %{pfx}m{k}{c} = extractvalue {F} %{pfx}m{k}, {ci}' for ci, c in enumerate('xyzw')]
            ls.append(f'  %{pfx}d{k} = call float @dx.op.dot3.f32(i32 55, float %{pfx}m{k}x, float %{pfx}m{k}y, float %{pfx}m{k}z, float {world[0]}, float {world[1]}, float {world[2]})')
            ls.append(f'  %{pfx}c{k} = fadd fast float %{pfx}d{k}, %{pfx}m{k}w')
        ls.append('  br label %sm.p1.proj')
        return ls

    # Phase 1: project & issue cross-eye t9 prefetch ONLY (no stall!)
    phase1 = [
        f'  %sm.stereo = xor i1 {mono}, true',
        f'  %sm.part = fcmp fast olt float {conf}, 1.000000e+00',
        f'  %sm.eye = xor i1 {fpp}, true',
        f'  %sm.near = fcmp fast ogt float {depth}, 0.000000e+00',
        '  %sm.g0 = and i1 %sm.stereo, %sm.part',
        '  %sm.g1 = and i1 %sm.g0, %sm.eye',
        '  %sm.go = and i1 %sm.g1, %sm.near',
        '  br i1 %sm.go, label %sm.p1.body, label %sm.p1.join',
        '',
        'sm.p1.body:',
        f'  %sm.dims = call {F} @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {b0}, i32 3)',
        f'  %sm.w = extractvalue {F} %sm.dims, 0',
        f'  %sm.h = extractvalue {F} %sm.dims, 1',
        '  %sm.hw = fmul fast float %sm.w, 5.000000e-01',
        f'  %sm.eyerow = call {I} @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {b1}, i32 {EYE_ROW})',
        f'  %sm.eyeval = extractvalue {I} %sm.eyerow, {EYE_LANE}',
        '  %sm.left = icmp eq i32 %sm.eyeval, 1',
        '  br i1 %sm.left, label %sm.mR, label %sm.mL',
        '',
    ] + _mat_block('sm.mR', FORWARD_ROWS[1], 'smR.') + [''] + _mat_block('sm.mL', FORWARD_ROWS[0], 'smL.') + [
        '',
        'sm.p1.proj:',
        '  %sm.c0 = phi float [ %smR.c0, %sm.mR ], [ %smL.c0, %sm.mL ]',
        '  %sm.c1 = phi float [ %smR.c1, %sm.mR ], [ %smL.c1, %sm.mL ]',
        '  %sm.c2 = phi float [ %smR.c2, %sm.mR ], [ %smL.c2, %sm.mL ]',
        '  %sm.c3 = phi float [ %smR.c3, %sm.mR ], [ %smL.c3, %sm.mL ]',
        '  %sm.iw = fdiv fast float 1.000000e+00, %sm.c3',
        '  %sm.nx = fmul fast float %sm.c0, %sm.iw',
        '  %sm.ny = fmul fast float %sm.c1, %sm.iw',
        '  %sm.nz0 = fmul fast float %sm.c2, %sm.iw',
        '  %sm.qw = fmul fast float %sm.hw, 5.000000e-01',
        '  %sm.qh = fmul fast float %sm.h, 5.000000e-01',
        '  %sm.nqh = fsub fast float -0.000000e+00, %sm.qh',
        '  %sm.ex = call float @dx.op.tertiary.f32(i32 46, float %sm.nx, float %sm.qw, float %sm.qw)',
        '  %sm.ey = call float @dx.op.tertiary.f32(i32 46, float %sm.ny, float %sm.nqh, float %sm.qh)',
        '  %sm.v0 = fcmp fast ogt float %sm.c3, 0.000000e+00',
        '  %sm.v1 = fcmp fast oge float %sm.ex, 0.000000e+00',
        '  %sm.v2 = fcmp fast olt float %sm.ex, %sm.hw',
        '  %sm.v3 = fcmp fast oge float %sm.ey, 0.000000e+00',
        '  %sm.v4 = fcmp fast olt float %sm.ey, %sm.h',
        '  %sm.v01 = and i1 %sm.v0, %sm.v1',
        '  %sm.v23 = and i1 %sm.v2, %sm.v3',
        '  %sm.v03 = and i1 %sm.v01, %sm.v23',
        '  %sm.inside = and i1 %sm.v03, %sm.v4',
        '  br i1 %sm.inside, label %sm.p1.ld, label %sm.p1.join',
        '',
        'sm.p1.ld:',
        '  %sm.off = select i1 %sm.left, float %sm.hw, float 0.000000e+00',
        '  %sm.sx = fadd fast float %sm.ex, %sm.off',
        '  %sm.tx0 = fptoui float %sm.sx to i32',
        '  %sm.ty0 = fptoui float %sm.ey to i32',
        f'  %sm.cl = call %dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32 66, %dx.types.Handle {t9}, i32 0, i32 %sm.tx0, i32 %sm.ty0, i32 undef, i32 undef, i32 undef, i32 undef)',
        '  %sm.cq0 = extractvalue %dx.types.ResRet.f32 %sm.cl, 0',
        '  %sm.tyS = shl i32 %sm.ty0, 16',
        '  %sm.xy0 = or i32 %sm.tx0, %sm.tyS',
        '  br label %sm.p1.join',
        '',
        'sm.p1.join:',
        f'  %sm.cq = phi float [ 0.000000e+00, %{join} ], [ 0.000000e+00, %sm.p1.proj ], [ %sm.cq0, %sm.p1.ld ]',
        f'  %sm.nz = phi float [ 0.000000e+00, %{join} ], [ 0.000000e+00, %sm.p1.proj ], [ %sm.nz0, %sm.p1.ld ]',
        f'  %sm.xy = phi i32 [ 0, %{join} ], [ 0, %sm.p1.proj ], [ %sm.xy0, %sm.p1.ld ]',
    ]

    # Phase 2: consume already-resident %sm.cq at SSR composite; only load t0 + t8 on the ~1-2% where cq > conf
    phase2 = [
        f'  %sm.more = fcmp fast ogt float %sm.cq, {conf}',
        '  br i1 %sm.more, label %sm.dz, label %sm.join',
        '',
        'sm.dz:',
        '  %sm.tx = and i32 %sm.xy, 65535',
        '  %sm.ty = lshr i32 %sm.xy, 16',
        f'  %sm.dl = call %dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32 66, %dx.types.Handle {t0}, i32 0, i32 %sm.tx, i32 %sm.ty, i32 undef, i32 undef, i32 undef, i32 undef)',
        '  %sm.dq = extractvalue %dx.types.ResRet.f32 %sm.dl, 0',
        '  %sm.dd = fsub fast float %sm.dq, %sm.nz',
        '  %sm.ad = call float @dx.op.unary.f32(i32 6, float %sm.dd)',
        f'  %sm.lim = fmul fast float %sm.nz, {lit(TOLERANCE)}',
        '  %sm.same = fcmp fast olt float %sm.ad, %sm.lim',
        '  br i1 %sm.same, label %sm.mix, label %sm.join',
        '',
        'sm.mix:',
        f'  %sm.ql = call %dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32 66, %dx.types.Handle {t8}, i32 0, i32 %sm.tx, i32 %sm.ty, i32 undef, i32 undef, i32 undef, i32 undef)',
        '  %sm.q0 = extractvalue %dx.types.ResRet.f32 %sm.ql, 0',
        '  %sm.q1 = extractvalue %dx.types.ResRet.f32 %sm.ql, 1',
        '  %sm.q2 = extractvalue %dx.types.ResRet.f32 %sm.ql, 2',
        f'  %sm.gain = fsub fast float %sm.cq, {conf}',
        f'  %sm.ws = fmul fast float %sm.gain, {lit(STRENGTH)}',
        '  %sm.wt = call float @dx.op.unary.f32(i32 7, float %sm.ws)',
        '  %sm.has = fcmp fast ogt float %sm.wt, 0.000000e+00',
        f'  %sm.fc = call float @dx.op.tertiary.f32(i32 46, float %sm.wt, float %sm.gain, float {conf})',
        '  %sm.keep = fsub fast float 1.000000e+00, %sm.wt',
        f'  %sm.ao = fmul fast float %sm.keep, {conf}',
        '  %sm.bq = fmul fast float %sm.wt, %sm.cq',
        '  %sm.ic = fdiv fast float 1.000000e+00, %sm.fc',
    ]
    for comp, name in enumerate('rgb'):
        phase2 += [
            f'  %sm.p{name} = fmul fast float %sm.ao, {own[comp]}',
            f'  %sm.s{name} = call float @dx.op.tertiary.f32(i32 46, float %sm.bq, float %sm.q{comp}, float %sm.p{name})',
            f'  %sm.u{name} = fmul fast float %sm.s{name}, %sm.ic',
            f'  %sm.m{name} = select i1 %sm.has, float %sm.u{name}, float {own[comp]}',
        ]
    keep2 = lambda v: f'[ {v}, %{p2_blk} ], [ {v}, %sm.dz ]'
    phase2 += [
        f'  %sm.mc = select i1 %sm.has, float %sm.fc, float {conf}',
        '  br label %sm.join',
        '',
        'sm.join:',
        f'  %sm.c = phi float {keep2(conf)}, [ %sm.mc, %sm.mix ]',
    ] + [f'  %sm.{name} = phi float {keep2(own[comp])}, [ %sm.m{name}, %sm.mix ]'
         for comp, name in enumerate('rgb')]
    return ir[:cut1] + '\n'.join(phase1) + '\n' + mid_region + '\n'.join(phase2) + '\n' + tail_region


def opt_spec_cone_ao(ir):
    """Warp-uniform WaveActiveAnyTrue skip for the 115-line bent-normal Specular Cone Occlusion block
    (3x acos/sqrt, log2, 2x exp2, 2x fdiv) when an entire warp is unoccluded (1 - AO < 1e-6) or disabled,
    plus replace pow(1-NdotV, 3) log2/exp2 with x^3."""
    m = re.search(
        r'(?m)^  (%\d+) = fcmp fast olt float (%\d+), 0x3EB0C6F7A0000000\n'
        r'([\s\S]+?)'
        r'^  (%\d+) = xor i1 (%\d+), true\n'
        r'  (%\d+) = icmp eq i32 (%\d+), 3\n'
        r'  (%\d+) = and i1 \6, \4\n'
        r'  (%\d+) = or i1 \1, \8\n'
        r'  (%\d+) = select i1 \9, float 1\.000000e\+00, float (%\d+)\n'
        r'  (%\d+) = select i1 \9, float 1\.000000e\+00, float (%\d+)$', ir)
    if not m:
        return ir
    occ_lt, mid, not_flag_v, flag_v, mm_v = m.group(1), m.group(3), m.group(4), m.group(5), m.group(7)
    out_d, calc_d, out_s, calc_s = m.group(10), m.group(11), m.group(12), m.group(13)
    pre_lbls = re.findall(r'(?m)^(?:; <label>:(\d+)|([A-Za-z_.$][\w.$]*):)', ir[:m.start()])
    pred_blk = pre_lbls[-1][0] or pre_lbls[-1][1]
    mid_lbls = re.findall(r'(?m)^(?:; <label>:(\d+)|([A-Za-z_.$][\w.$]*):)', mid)
    end_blk = mid_lbls[-1][0] or mid_lbls[-1][1]
    after = ir[m.end():]
    after_uses = set(re.findall(r'(?<![\w.])%\d+\b', after))
    mid_defs = set(re.findall(r'(?m)^  (%\d+) = ', mid)) - {calc_d, calc_s}
    leaked = mid_defs & after_uses
    hoisted = []
    for lv in sorted(leaked):
        ml = re.search(r'(?m)^  ' + re.escape(lv) + r' = call %dx\.types\.CBufRet\.\w+ @dx\.op\.cbufferLoadLegacy\.\w+\([^\n]+\n', mid)
        if not ml:
            return ir
        hoisted.append(ml.group(0).rstrip('\n'))
        mid = mid[:ml.start()] + mid[ml.end():]
    mid_opt = re.sub(
        r'(?m)^  (%\d+) = call float @dx\.op\.unary\.f32\(i32 23, float (%\d+)\)[^\n]*\n'
        r'  (%\d+) = fmul fast float \1, 3\.000000e\+00\n'
        r'  (%\d+) = call float @dx\.op\.unary\.f32\(i32 21, float \3\)[^\n]*$',
        lambda pm: f'  %sao.sq = fmul fast float {pm.group(2)}, {pm.group(2)}\n  {pm.group(4)} = fmul fast float %sao.sq, {pm.group(2)}',
        mid, count=1)
    mid_opt = re.sub(r', %' + re.escape(pred_blk) + r' \]', ', %sao.calc ]', mid_opt)
    after = re.sub(r', %' + re.escape(end_blk) + r' \]', ', %sao.join ]', after)
    occ_line = ir[m.start():m.start() + ir[m.start():].index('\n')]
    gate = '\n'.join(hoisted + [
        occ_line,
        f'  {not_flag_v} = xor i1 {flag_v}, true',
        f'  %sao.m3 = icmp eq i32 {mm_v}, 3',
        f'  %sao.m3n = and i1 %sao.m3, {not_flag_v}',
        f'  %sao.skip = or i1 {occ_lt}, %sao.m3n',
        '  %sao.need = xor i1 %sao.skip, true',
        '  %sao.any = call i1 @dx.op.waveAnyTrue(i32 113, i1 %sao.need)',
        '  br i1 %sao.any, label %sao.calc, label %sao.join',
        '',
        'sao.calc:',
        mid_opt.rstrip('\n'),
        f'  %sao.rd = select i1 %sao.skip, float 1.000000e+00, float {calc_d}',
        f'  %sao.rs = select i1 %sao.skip, float 1.000000e+00, float {calc_s}',
        '  br label %sao.join',
        '',
        'sao.join:',
        f'  {out_d} = phi float [ 1.000000e+00, %{pred_blk} ], [ %sao.rd, %{end_blk} ]',
        f'  {out_s} = phi float [ 1.000000e+00, %{pred_blk} ], [ %sao.rs, %{end_blk} ]',
    ])
    return _ensure_wave_any_true(ir[:m.start()] + gate + after)


def opt_emissive(ir):
    """Warp-uniform WaveActiveAnyTrue skip for emissive CB/t37 loads and math when an entire warp has
    emissive <= 0 (~95% of warps), and replace pow(e, 4) log2/exp2 with e^2 * e^2 (0-safe for mixed warps)."""
    b12 = handle(ir, 2, 12)
    m = re.search(
        r'(?m)^  (%\d+) = call ' + re.escape(F) + r' @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle '
        + re.escape(b12) + r', i32 47\)[^\n]*\n'
        r'([\s\S]{100,1200}?)'
        r'  (%\d+) = fmul fast float (%\d+), 3\.200000e\+01\n'
        r'  (%\d+) = call float @dx\.op\.unary\.f32\(i32 7, float \3\)[^\n]*\n'
        r'([\s\S]{200,3200}?)'
        r'  (%\d+) = fmul fast float %\d+, (%\d+)\n'
        r'  (%\d+) = fmul fast float %\d+, \8\n'
        r'  (%\d+) = fmul fast float %\d+, \8\n'
        r'  (%\d+) = fadd fast float (%\d+), \7\n'
        r'  (%\d+) = fadd fast float (%\d+), \9\n'
        r'  (%\d+) = fadd fast float (%\d+), \10$', ir)
    if not m:
        return ir
    emiss_v = m.group(4)
    out_r, in_r, out_g, in_g, out_b, in_b = m.group(11), m.group(12), m.group(13), m.group(14), m.group(15), m.group(16)
    chunk = m.group(0)
    if '\n; <label>:' in chunk or '  br ' in chunk:
        return ir
    pre_lbls = re.findall(r'(?m)^(?:; <label>:(\d+)|([A-Za-z_.$][\w.$]*):)', ir[:m.start()])
    pred_blk = pre_lbls[-1][0] or pre_lbls[-1][1]
    chunk_defs = set(re.findall(r'(?m)^  (%\d+) = ', chunk)) - {out_r, out_g, out_b}
    after = ir[m.end():]
    if chunk_defs & set(re.findall(r'(?<![\w.])%\d+\b', after)):
        return ir
    chunk_opt = re.sub(
        r'(?m)^  (%\d+) = call float @dx\.op\.unary\.f32\(i32 23, float ' + re.escape(emiss_v) + r'\)[^\n]*\n'
        r'  (%\d+) = fmul fast float \1, 4\.000000e\+00\n'
        r'  (%\d+) = call float @dx\.op\.unary\.f32\(i32 21, float \2\)[^\n]*$',
        lambda pm: f'  %em.e2 = fmul fast float {emiss_v}, {emiss_v}\n  {pm.group(3)} = fmul fast float %em.e2, %em.e2',
        chunk, count=1)
    after = re.sub(r', %' + re.escape(pred_blk) + r' \]', ', %em.join ]', after)
    chunk_opt = _sub_vars(chunk_opt, {out_r: '%em.cr', out_g: '%em.cg', out_b: '%em.cb'})
    gate = '\n'.join([
        f'  %em.on = fcmp fast ogt float {emiss_v}, 0.000000e+00',
        '  %em.any = call i1 @dx.op.waveAnyTrue(i32 113, i1 %em.on)',
        '  br i1 %em.any, label %em.calc, label %em.join',
        '',
        'em.calc:',
        chunk_opt,
        '  br label %em.join',
        '',
        'em.join:',
        f'  {out_r} = phi float [ %em.cr, %em.calc ], [ {in_r}, %{pred_blk} ]',
        f'  {out_g} = phi float [ %em.cg, %em.calc ], [ {in_g}, %{pred_blk} ]',
        f'  {out_b} = phi float [ %em.cb, %em.calc ], [ {in_b}, %{pred_blk} ]',
    ])
    return _ensure_wave_any_true(ir[:m.start()] + gate + after)


def opt_ambient_micro(ir):
    """Lossless micro-cleanups: drop redundant 2nd R-normalization, dedup cb2[i*8+7] load inside probe loop,
    and avoid computing both eye and centre sqrt() on material 21/30 distance."""
    # 1. Duplicate R-normalization: normalize(normalize(v)) -> normalize(v)
    m_rn = re.search(
        r'(?m)^  (%\d+) = call float @dx\.op\.dot3\.f32\(i32 55, float (%\d+), float (%\d+), float (%\d+), float \2, float \3, float \4\)[^\n]*\n'
        r'  (%\d+) = call float @dx\.op\.unary\.f32\(i32 25, float \1\)[^\n]*\n'
        r'  (%\d+) = fmul fast float \2, \5\n'
        r'  (%\d+) = fmul fast float \3, \5\n'
        r'  (%\d+) = fmul fast float \4, \5\n', ir)
    if m_rn:
        rx, ry, rz = m_rn.group(6), m_rn.group(7), m_rn.group(8)
        m_rn2 = re.search(
            r'(?m)^  (%\d+) = call float @dx\.op\.dot3\.f32\(i32 55, float ' + re.escape(rx) + r', float ' + re.escape(ry) + r', float ' + re.escape(rz) + r', float ' + re.escape(rx) + r', float ' + re.escape(ry) + r', float ' + re.escape(rz) + r'\)[^\n]*\n'
            r'  (%\d+) = call float @dx\.op\.unary\.f32\(i32 25, float \1\)[^\n]*\n'
            r'  (%\d+) = fmul fast float \2, ' + re.escape(rx) + r'\n'
            r'  (%\d+) = fmul fast float \2, ' + re.escape(ry) + r'\n'
            r'  (%\d+) = fmul fast float \2, ' + re.escape(rz) + r'\n', ir[m_rn.end():])
        if m_rn2:
            rx2, ry2, rz2 = m_rn2.group(3), m_rn2.group(4), m_rn2.group(5)
            pos = m_rn.end() + m_rn2.start()
            ir = ir[:pos] + _sub_vars(ir[pos + len(m_rn2.group(0)):], {rx2: rx, ry2: ry, rz2: rz})

    # 2. Duplicate cb2[i*8+7] load inside local env-probe loop (f32 load followed by i32 load of same index)
    m_cb2 = re.search(
        r'(?m)^  (%\d+) = or i32 %\d+, 7\n'
        r'  (%\d+) = call ' + re.escape(F) + r' @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle (%\d+), i32 \1\)[^\n]*\n', ir)
    if m_cb2:
        idx_v, ld_f, cb2_h = m_cb2.group(1), m_cb2.group(2), m_cb2.group(3)
        m_cb2_i = re.search(
            r'(?m)^  (%\d+) = call ' + re.escape(I) + r' @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle '
            + re.escape(cb2_h) + r', i32 ' + re.escape(idx_v) + r'\)[^\n]*\n'
            r'  (%\d+) = extractvalue ' + re.escape(I) + r' \1, 3$', ir[m_cb2.end():])
        if m_cb2_i:
            p = m_cb2.end() + m_cb2_i.start()
            rep = f'  %cb2.wf = extractvalue {F} {ld_f}, 3\n  {m_cb2_i.group(2)} = bitcast float %cb2.wf to i32'
            ir = ir[:p] + rep + ir[p + len(m_cb2_i.group(0)):]

    # 3. Double sqrt on mat 21/30 distance: branch on mono BEFORE computing eye sqrt so stereo skips eye sqrt
    b0, b1 = handle(ir, 2, 0), handle(ir, 2, 1)
    m_m21 = re.search(
        r'(?m)^  (%\d+) = call ' + re.escape(F) + r' @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle '
        + re.escape(b1) + r', i32 36\)[^\n]*\n'
        r'  (%\d+) = extractvalue ' + re.escape(F) + r' \1, 0\n'
        r'  (%\d+) = extractvalue ' + re.escape(F) + r' \1, 1\n'
        r'  (%\d+) = extractvalue ' + re.escape(F) + r' \1, 2\n'
        r'  (%\d+) = fsub fast float \2, %\d+\n'
        r'  (%\d+) = fsub fast float \3, %\d+\n'
        r'  (%\d+) = fsub fast float \4, %\d+\n'
        r'  (%\d+) = fmul fast float \5, \5\n'
        r'  (%\d+) = fmul fast float \6, \6\n'
        r'  (%\d+) = fadd fast float \8, \9\n'
        r'  (%\d+) = fmul fast float \7, \7\n'
        r'  (%\d+) = fadd fast float \10, \11\n'
        r'  (%\d+) = call float @dx\.op\.unary\.f32\(i32 24, float \12\)[^\n]*\n'
        r'  (%\d+) = call ' + re.escape(I) + r' @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle '
        + re.escape(b0) + r', i32 32\)[^\n]*\n'
        r'  (%\d+) = extractvalue ' + re.escape(I) + r' \14, 0\n'
        r'  (%\d+) = icmp eq i32 \15, 0\n'
        r'  br i1 \16, label %(\d+), label %(\d+)$', ir)
    if m_m21:
        sq1_v, mono_v, lbl_jn, lbl_st = m_m21.group(13), m_m21.group(16), m_m21.group(17), m_m21.group(18)
        pre_lbls = re.findall(r'(?m)^(?:; <label>:(\d+)|([A-Za-z_.$][\w.$]*):)', ir[:m_m21.start()])
        pred_blk = pre_lbls[-1][0] or pre_lbls[-1][1]
        lines_all = m_m21.group(0).splitlines()
        eye_calc = '\n'.join(lines_all[:13])
        flag_chk = '\n'.join(lines_all[13:16])
        after = ir[m_m21.end():]
        if f'[ {sq1_v}, %{pred_blk} ]' in after:
            after = after.replace(f'[ {sq1_v}, %{pred_blk} ]', f'[ {sq1_v}, %m21.mono ]', 1)
            repl = '\n'.join([
                flag_chk,
                f'  br i1 {mono_v}, label %m21.mono, label %{lbl_st}',
                '',
                'm21.mono:',
                eye_calc,
                f'  br label %{lbl_jn}',
            ])
            ir = ir[:m_m21.start()] + repl + after
    return ir


def optimize_ambient(ir, with_merge=True):
    """Apply all lossless ambient optimizations (both Stereo and Mono stay bit-exact)."""
    ir = unify_stereo_mono(ir)
    if with_merge and re.search(r'(?m)^  %\d+ = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 0, i32 \d+, i32 9, i1 false\)', ir):
        ir = merge_split_prefetch(ir)
    ir = branch_fpp_world_pos(ir)
    ir = early_sky_exit(ir)
    ir = hoist_t9_to_sky_ok(ir)
    ir = opt_spec_cone_ao(ir)
    ir = opt_emissive(ir)
    ir = opt_ambient_micro(ir)
    ir = _renumber_unnamed(ir)
    return ir


def build(original, with_merge=True, per_eye_dispatch=False, opt_ambient=False):
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        ir = eye_view(ham.disassemble(original, work), per_eye_dispatch)
        if opt_ambient:
            ir = optimize_ambient(ir, with_merge=with_merge)
        elif with_merge:
            ir = merge(ir)
        container = ham.assemble(ir, work)
    if dc.dxil_hash(container) != container[4:20]:
        raise RuntimeError('validator output hash mismatch')
    return container


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--shaders', type=Path, required=True, help='original shaders named <fnv1a>.dxil')
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--forward', action='store_true',
                        help='build the forward material set (stereo_forward_shaders.txt; --shaders = shader_final.cache extract)')
    parser.add_argument('--ambient-251', action='store_true',
                        help='build all 20 deferred ambient 2.51 shaders (8 SSR + 12 eye-view-only) with lossless optimizations')
    parser.add_argument('--ambient-eye-out', type=Path,
                        help='also write the SSR-composite permutations without the merge (eye view only) here')
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    failed = 0
    ssr_set = SHADERS_251 if args.ambient_251 else SHADERS
    eye_set = EYE_VIEW_ONLY_251 if args.ambient_251 else EYE_VIEW_ONLY
    if args.ambient_eye_out and not args.forward:
        args.ambient_eye_out.mkdir(parents=True, exist_ok=True)
        for key, name in ssr_set.items():
            source = args.shaders / ('%016x.dxil' % key)
            if not source.exists():
                print('MISSING %016x %s' % (key, name)); failed += 1; continue
            original = source.read_bytes()
            if ham.fnv1a(original) != key:
                raise RuntimeError('%s does not hash to its name' % source)
            try:
                patched = build(original, with_merge=False, opt_ambient=True)
            except Exception as error:
                print('FAILED %016x %s (eye only): %s' % (key, name, error)); failed += 1; continue
            (args.ambient_eye_out / ('%016x.dxil' % key)).write_bytes(patched)
            print('OK %016x %s, eye only: %d -> %d bytes' % (key, name, len(original), len(patched)))
    if args.forward:
        rows = [line.split() for line in (Path(__file__).parent / 'stereo_forward_shaders.txt').read_text().splitlines()
                if line and not line.startswith('#')]
        work = [(int(h, 16), 'forward %s' % stage, mode == 'fresh', False) for h, stage, mode in rows]
    elif args.ambient_251:
        work = [(key, name, False, True) for key, name in list(SHADERS_251.items()) + list(EYE_VIEW_ONLY_251.items())]
    else:
        work = [(key, name, key in LIGHT_PASS, key not in LIGHT_PASS) for key, name in
                list(SHADERS.items()) + list(EYE_VIEW_ONLY.items()) + list(LIGHT_PASS.items())]
    for key, name, per_eye_dispatch, is_amb in work:
        source = args.shaders / ('%016x.dxil' % key)
        if not source.exists():
            print('MISSING %016x %s' % (key, name)); failed += 1; continue
        original = source.read_bytes()
        if ham.fnv1a(original) != key:
            raise RuntimeError('%s does not hash to its name' % source)
        try:
            patched = build(original, with_merge=key in ssr_set, per_eye_dispatch=per_eye_dispatch, opt_ambient=is_amb)
        except Exception as error:
            print('FAILED %016x %s: %s' % (key, name, error)); failed += 1; continue
        (args.out / ('%016x.dxil' % key)).write_bytes(patched)
        print('OK %016x %s: %d -> %d bytes' % (key, name, len(original), len(patched)))
    return 1 if failed else 0


if __name__ == '__main__':
    sys.exit(main())
