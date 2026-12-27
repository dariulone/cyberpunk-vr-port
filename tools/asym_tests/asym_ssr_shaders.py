"""Screen-space reflection shaders patched for the asymmetric projection (docs: memory cpvr-asym-projection).

The engine's SSR (render-graph node 0x157B24) rebuilds every pixel's view-space position from its NDC and
depth with the symmetric tangents of its own constant block (b6 row 17.zw):

    p = ( tanX * (2u - 1) * z,  tanY * (2v - 1) * z,  z )        (v from the top, tanY < 0)

and then projects points along the reflected ray back to the screen with the full projection in b6 rows 0-3,
which carries the NDC shift Stereo/AsymProjection.cpp gives each eye. Under the shift the two disagree: the
reconstructed point projects ~shift * size / 2 pixels away from the pixel it came from (116 px per eye on a
Quest 3 at 960 px), so the march starts in the wrong place and runs in the wrong direction, mirrored in the
two eyes. ScreenSpacePlanarReflections, the probes and the lighting use full matrices and are fine
(ndc_tangent_scan.py).

Each recipe takes the projection's own centre off the NDC wherever it is scaled by a tangent, so the
reconstruction is the exact inverse of the shader's projection:

    x:  (2u - 1) - r0.z / r3.z            y:  (2v - 1) + r1.z / r3.z     (r = b6 rows 0, 1, 3)

With no shift the centre is the TAA jitter alone, a fraction of a pixel; the engine's own reconstruction
leaves even that out, so the twin is also the more exact inverse at rest.

Output: <FNV-1a of the original>.dxil, a signed container with nothing appended, loaded from `asym_ssr\\`
beside the plugin like the fog twins from `asym\\` (Render/HiddenAreaShaders.cpp, CyberpunkVR_AsymSsrPatch).

--es-out DIR also writes the traces (TRACES, PLANAR) without the wide merge for `asym_ssr_es\\`: engine stereo never
tags the block for it (ssr_merge.rs Prepare), so the store, header ring and lookup are dead there. shader_patches.rs
binds them in place of the `asym_ssr\\` twin under engine stereo. FILL is the merge alone (cheap with its switch off)
and the rest have no merge: no ES twin.

  py -3.13 -B asym_ssr_shaders.py --shaders DIR_WITH_ORIGINAL_DXIL --out OUT_DIR [--es-out DIR]
"""
import argparse
import re
import struct
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'hidden_area_tests'))
import ham_shaders as ham          # disassemble / assemble / fnv1a
import dxil_container as dc

# The indirect traces differ by SSR quality (UserSettings ScreenSpaceReflectionsQuality, applied at launch):
# Low 5663 + 8c54, Medium 5663 + 8e29, High 8e29 + cbf5, Ultra cbf5 + 0d0d, Insane 0d0d (ssr_census.py).
SHADERS = {
    0x78cc00b0064fdcc3: 'ScreenSpaceReflections trace',
    0x5663e7e429cb06f7: 'ScreenSpaceReflections trace, indirect (Low, Medium)',
    0x8e29e9279bc461ad: 'ScreenSpaceReflections trace, indirect (Medium, High)',
    0x8c54cd58991d44b2: 'ScreenSpaceReflections trace, indirect (Low)',
    0xcbf5910cf3345d82: 'ScreenSpaceReflections trace, indirect (High, Ultra)',
    0x0d0d144348ca7372: 'ScreenSpaceReflections trace, indirect (Ultra, Insane)',
    0x057c1b9099263e6d: 'ScreenSpacePlanarReflections trace (node 0x78A6B8, same block layout)',
    0xc36da84c6344378a: 'ScreenSpaceReflections confidence clear of the tiles without coarse hits (wide merge only)',
}

# Where the block (b6) keeps what the recipes read: 2.31's rows. Game 2.5 put the first-person plane's own
# projection and rotation in rows 16-31 (picked per pixel by material) and moved the rest down; its values are in
# tools/patchday/regen_twins.py LAYOUT (tangents 33.zw, pixel scale 32.zw, pixel offset 36.xy, 656 bytes).
TANGENT_ROW = 17                # .zw the symmetric tangents the reconstruction scales the NDC by
PIXEL_SCALE_ROW = 16            # .zw 2 / width, 2 / height
PIXEL_OFFSET = (19, 2)          # row and first component of the pixel offset taken off before the scale

HANDLE = re.compile(r'(?m)^  (%\d+) = call %dx\.types\.Handle @dx\.op\.createHandle\(i32 57, i8 2, i32 \d+, i32 (\d+), i1 false\)')
LOAD = r'(?m)^  (%\d+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, %dx\.types\.Handle {h}, i32 {row}\)'
PRELUDE = (
    '  {q}l0 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {h}, i32 {row})\n'
    '  {q}c0 = extractvalue %dx.types.CBufRet.f32 {q}l0, 2\n'
    '  {q}l3 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {h}, i32 3)\n'
    '  {q}w = extractvalue %dx.types.CBufRet.f32 {q}l3, 2\n'
    '  {q}q = fdiv fast float {q}c0, {q}w\n'
    '  {q}ok = fcmp fast one float {q}w, 0.000000e+00\n'
    '  {q}c = select i1 {q}ok, float {q}q, float 0.000000e+00\n'
    '  {q}n = {op} fast float {ndc}, {q}c\n'
    '  {out} = fmul fast float {other}, {q}n')


def cbv_handle(ir, register):
    found = [h for h, r in HANDLE.findall(ir) if int(r) == register]
    if len(found) != 1:
        raise ValueError('expected one handle for b%d, found %d' % (register, len(found)))
    return found[0]


def shift_reconstruction(ir):
    b6 = cbv_handle(ir, 6)
    tangents = {}                     # value -> axis (0 = x from .z, 1 = y from .w)
    for load in re.findall(LOAD.format(h=re.escape(b6), row=TANGENT_ROW), ir):
        for comp, axis in ((2, 0), (3, 1)):
            for v in re.findall(r'(?m)^  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 ' + re.escape(load) + ', %d$' % comp, ir):
                tangents[v] = axis
    if not tangents:
        raise ValueError('no b6 row %d tangent' % TANGENT_ROW)
    # 2.5 picks the tangents per pixel (row 17 normally, others in the engine's two-halves mode, which the port
    # never turns on): a select or phi with a row 17 tangent on one side is that axis' tangent all the same
    for v, d in re.findall(r'(?m)^  (%\d+) = ((?:select i1 %\d+, |phi )float .*)$', ir):
        axes = {tangents[x] for x in re.findall(r'(%\d+)(?=[ ,\]]|$)', d) if x in tangents}
        if len(axes) == 1:
            tangents[v] = axes.pop()
    # a value that IS a tangent, or a product with one (z * tangent)
    scaled = dict(tangents)
    for v, axis in tangents.items():
        for out in re.findall(r'(?m)^  (%\d+) = fmul fast float (?:%\d+, ' + re.escape(v) + '|' + re.escape(v) + r', %\d+)$', ir):
            scaled[out] = axis
    ndc = set(re.findall(r'(?m)^  (%\d+) = fadd fast float %\d+, -1\.000000e\+00$', ir))
    sites = []
    for m in re.finditer(r'(?m)^  (%\d+) = fmul fast float (%\d+), (%\d+)$', ir):
        out, a, b = m.groups()
        for n, other in ((a, b), (b, a)):
            if n in ndc and other in scaled:
                sites.append((out, n, other, scaled[other]))
    axes = sorted({s[3] for s in sites})
    if axes != [0, 1]:
        raise ValueError('reconstruction sites found for axes %s, expected both' % axes)
    for k, (out, n, other, axis) in enumerate(sites):
        prelude = PRELUDE.format(q='%%asym.ssr.%d.' % k, h=b6, row=axis, op='fsub' if axis == 0 else 'fadd',
                                 ndc=n, out=out, other=other)
        ir, count = re.subn(r'(?m)^  ' + re.escape(out) + r' = fmul fast float .*$', lambda _m: prelude, ir, count=1)
        if count != 1:
            raise ValueError('site %s not rewritten' % out)
    return ir, len(sites)


EDGE = re.compile(r'(?m)^  (%\d+) = call float @dx\.op\.unary\.f32\(i32 7, float (%\d+)\)')


def shared_view_fade(ir):
    """The screen-edge fade on the hit, sat(10 - 20 |u - 0.5|), also fades the hits the other eye cannot see.

    Each eye's own window reaches further outwards than the other's; a hit there exists in this eye's picture
    only, so this eye reflects it and the other falls back to the probe -- the same window reflects different
    things in the two eyes. With mirrored eyes the shared part of the two windows is, in this eye's UV,
    [max(c, 0), 1 + min(c, 0)], c the NDC x of this eye's projection centre (r0.z / r3.z, as above). The x fade
    becomes min(its own, the same 0.05 ramp at those bounds): without a shift the bounds are the screen's and
    the fade is the engine's. A shader without the fade (the tile classifier) is left as it is."""
    b6 = cbv_handle(ir, 6)
    defs = dict(re.findall(r'(?m)^  (%\d+) = (.*)$', ir))
    fades = []
    for out, arg in EDGE.findall(ir):
        m = re.fullmatch(r'fsub fast float 1\.000000e\+01, (%\d+)', defs.get(arg, ''))
        m = m and re.fullmatch(r'fmul fast float (%\d+), 2\.000000e\+01', defs.get(m.group(1), ''))
        m = m and re.fullmatch(r'call float @dx\.op\.unary\.f32\(i32 6, float (%\d+)\)\s*(;.*)?', defs.get(m.group(1), ''))
        m = m and re.fullmatch(r'fadd fast float (%\d+), -5\.000000e-01', defs.get(m.group(1), ''))
        if m:
            fades.append((out, m.group(1)))
    if not fades:
        return ir, 0
    if len(fades) % 2:
        raise ValueError('expected edge fades in x/y pairs, found %d' % len(fades))
    for k in range(0, len(fades), 2):
        out, u = fades[k]                       # x comes first of each pair
        q = '%%asym.ov.%d.' % k
        block = '\n'.join([
            f'  {q}l0 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {b6}, i32 0)',
            f'  {q}c0 = extractvalue %dx.types.CBufRet.f32 {q}l0, 2',
            f'  {q}l3 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {b6}, i32 3)',
            f'  {q}w = extractvalue %dx.types.CBufRet.f32 {q}l3, 2',
            f'  {q}q = fdiv fast float {q}c0, {q}w',
            f'  {q}ok = fcmp fast one float {q}w, 0.000000e+00',
            f'  {q}c = select i1 {q}ok, float {q}q, float 0.000000e+00',
            f'  {q}lo = call float @dx.op.binary.f32(i32 35, float {q}c, float 0.000000e+00)',
            f'  {q}cn = call float @dx.op.binary.f32(i32 36, float {q}c, float 0.000000e+00)',
            f'  {q}hi = fadd fast float {q}cn, 1.000000e+00',
            f'  {q}da = fsub fast float {u}, {q}lo',
            f'  {q}fa = fmul fast float {q}da, 2.000000e+01',
            f'  {q}sa = call float @dx.op.unary.f32(i32 7, float {q}fa)',
            f'  {q}db = fsub fast float {q}hi, {u}',
            f'  {q}fb = fmul fast float {q}db, 2.000000e+01',
            f'  {q}sb = call float @dx.op.unary.f32(i32 7, float {q}fb)',
            f'  {q}s = call float @dx.op.binary.f32(i32 36, float {q}sa, float {q}sb)',
            f'  {q}r = call float @dx.op.binary.f32(i32 36, float {out}, float {q}s)']) + '\n'
        m = re.search(r'(?m)^  ' + re.escape(out) + r' = .*\n', ir)
        after = re.sub(re.escape(out) + r'(?![\w.])', q + 'r', ir[m.end():])
        ir = ir[:m.end()] + block + after
        ir = scale_hit_colour(ir, q)
    return ir, len(fades) // 2


def scale_hit_colour(ir, q):
    """The trace stores the hit's colour and its confidence (edge fade x distance x ...) in two targets; the
    colour carries no fade. Scaling only the confidence left a ghost of the one-eye hit, so the hit's colour
    takes the shared-view factor too: at 0 the ray leaves exactly what a miss leaves (colour 0, confidence 0).

    The confidence is followed from the x/y fade minimum through its fmul chain to the phi that merges it with
    the miss paths; the three phis beside it that take a value from the same block are the colour."""
    lines = ir.split('\n')
    uses = lambda v: [i for i, l in enumerate(lines)
                      if re.search(re.escape(v) + r'(?![\w.])', l) and not l.startswith('  %s =' % v)]
    v = re.search(r'(?m)^  (%\d+) = call float @dx\.op\.binary\.f32\(i32 36, float ' + re.escape(q + 'r') + r', float %\d+\)', ir)
    if not v:
        raise ValueError('no x/y fade minimum after %sr' % q)
    v = v.group(1)
    while True:
        users = uses(v)
        phis = [i for i in users if ' = phi float ' in lines[i]]
        if phis:
            break
        if len(users) != 1 or not re.match(r'  %\d+ = fmul fast float ', lines[users[0]]):
            raise ValueError('confidence chain from %s is not a single fmul' % v)
        v = re.match(r'  (%\d+) =', lines[users[0]]).group(1)
    if len(phis) != 1:
        raise ValueError('confidence %s merges in %d phis' % (v, len(phis)))
    src = re.search(r'\[ ' + re.escape(v) + r', (%\d+) \]', lines[phis[0]]).group(1)
    top = phis[0]
    while not lines[top - 1].startswith('; <label>'):
        top -= 1
    end = top
    while ' = phi ' in lines[end]:
        end += 1
    colour = []
    for i in range(top, end):
        hit = re.search(r'\[ (%\d+), ' + re.escape(src) + r' \]', lines[i])
        if i != phis[0] and hit:
            colour.append((i, hit.group(1)))
    if len(colour) != 3:
        raise ValueError('expected 3 colour phis beside %s, found %d' % (v, len(colour)))
    label = lines[top - 1].split()[1].split(':')[1]
    head = next(i for i, l in enumerate(lines) if re.match(r'; <label>:%s\s' % src[1:], l))
    br = next(i for i in range(head + 1, len(lines)) if lines[i].startswith('  br '))
    if lines[br] != '  br label %%%s' % label:
        raise ValueError('block %s does not fall through to %s: %s' % (src, label, lines[br]))
    scaled = []
    for k, (i, c) in enumerate(colour):
        name = '%scol%d' % (q, k)
        scaled.append('  %s = fmul fast float %s, %ss' % (name, c, q))
        lines[i] = lines[i].replace('[ %s, %s ]' % (c, src), '[ %s, %s ]' % (name, src))
    lines[br:br] = scaled
    return '\n'.join(lines)


# ---- the wide merge: the two eyes' traces as one wide display (Render/SsrWideMerge.cpp) ----------------
#
# Each eye's trace keeps its result in a store of its own (u16) and, where its own ray found less, takes the
# other eye's (u17) at the same surface point.
#
# Store: RWStructuredBuffer<uint3>, HEADER entries then one per pixel (index = HEADER + y * width + x):
#   x = R11G11B10 colour (the half-float bits cut to 11/11/10)
#   y = half view depth | confidence * 65535 << 16
#   z = the stamp of the pass that wrote it
# Header: RING slots of SLOT entries, slot stamp & 3 describing pass `stamp` (34 dwords: world->view rotation
# b6 rows 8-10 .xyz, camera position row 24 .xyz, projection rows 0-3, stamp, width, height, MERGE_MAGIC,
# pixel offset row 19 .zw), and entry LATEST = (newest stamp, MERGE_MAGIC, 0). Written by the first pixel of
# every 32x32 tile before the trace decides anything.
#
# The engine does not trace every tile every frame: its tile classifier (78cc...) sends a tile whose coarse,
# noisy rays all miss to a list that is only cleared (c36da...), and which tiles those are changes from frame
# to frame. So an entry is accepted up to MAX_AGE passes old, looked up through the camera of the pass that
# wrote it (the ring slot): the point is projected with the newest camera, and if the entry there is older,
# projected again with that entry's camera and accepted only if the entry there is from that same pass. The
# cleared tiles get the merge too (fill_merge): an eye's tile can have no hits of its own exactly where the
# other eye sees the reflection.
TRACES = {0x5663e7e429cb06f7, 0x8e29e9279bc461ad, 0x8c54cd58991d44b2, 0xcbf5910cf3345d82, 0x0d0d144348ca7372}
FILL = 0xc36da84c6344378a       # ScreenSpaceReflections: confidence 0 for the tiles without coarse hits
MERGE_MAGIC = 0x41734D31        # Render/SsrWideMerge.hpp kTag
CAMERA_ROW, STORE_ROW, MODE_ROW = 24, 25, 26
BLOCK_BYTES = 432               # CB_SSRRaymarch grown by the three rows
RING, SLOT = 4, 12
LATEST = RING * SLOT            # entry 48
HEADER = 52                     # entries before the pixels (Render/SsrWideMerge.hpp kHeaderEntries)
MAX_AGE = 3
MARGIN = 0.02                   # the other eye's confidence must exceed this eye's by this (ray noise)
OWN_SLOT, OTHER_SLOT = 16, 17   # u16 this eye's store, u17 the other's: in the root signature's u0+19, used by no
                                # SSR pass (the tile classifier binds its lists to u0-u3 AFTER the block upload)
STORE_TYPE = '%"class.RWStructuredBuffer<vector<unsigned int, 3> >"'
STRIDE = 12
STORE = re.compile(r'(?m)^  call void @dx\.op\.textureStore\.f32\(i32 67, %dx\.types\.Handle (%\d+), i32 (%\d+), i32 (%\d+), i32 undef, '
                   r'float (%\d+), float (%\d+), float (%\d+), float (%\d+), i8 15\)')


def i32(v):
    return v if v < 2 ** 31 else v - 2 ** 32


def flt(v):
    v, = struct.unpack('<f', struct.pack('<f', v))
    return '0x%016X' % struct.unpack('<Q', struct.pack('<d', v))[0]


def pixel_ndc(ir, pixel):
    """ndc = (float(pixel) + 0.5 - offset) * scale - 1, the trace's own pixel, as in its prologue."""
    defs = dict(re.findall(r'(?m)^  (%\d+) = (.*)$', ir))
    users = lambda v, pat: [o for o, d in defs.items() if re.fullmatch(pat % re.escape(v), d)]
    f = users(pixel, r'uitofp i32 %s to float')
    # 2.5: x goes through a phi first (the two-halves fold, off unless the engine turns its mode on)
    f += [o for v in f for o, d in defs.items() if re.fullmatch(r'phi float .*\[ %s, %%\d+ \].*' % re.escape(v), d)]
    c = [x for v in f for x in users(v, r'fadd fast float %s, 5\.000000e-01')]
    b = [x for v in c for x in users(v, r'fsub fast float %s, %%\d+')]
    a = [x for v in b for x in users(v, r'fmul fast float %s, %%\d+')]
    n = [x for v in a for x in users(v, r'fadd fast float %s, -1\.000000e\+00')]
    if not n:
        # 2.5 computes the pixel twice (each copy behind its own two-halves phi): the store's copy may not be
        # the one the reconstruction starts from -- take the one that is the same expression
        same = [v for v in defs if v != pixel and canonical(defs, v) == canonical(defs, pixel)]
        n = [pixel_ndc(ir, v) for v in same if re.fullmatch(r'fptoui float %\d+ to i32', defs[v])]
    if len(n) != 1:
        raise ValueError('pixel ndc of %s: %d candidates' % (pixel, len(n)))
    return n[0]


def canonical(defs, v, depth=0, memo=None):
    """v's expression with value names replaced by their own expressions (phi blocks left out), to tell two
    computations of the same value apart from different ones."""
    memo = {} if memo is None else memo
    if v not in defs or depth > 16:
        return v
    if v not in memo:
        d = re.sub(r'\s*;.*$', '', defs[v])
        if d.startswith('phi '):
            d = re.sub(r', %\d+ \]', ' ]', d)
        memo[v] = re.sub(r'%\d+', lambda m: '(' + canonical(defs, m.group(0), depth + 1, memo) + ')', d)
    return memo[v]


def view_position(ir, px, py):
    """This pixel's view-space position as the (shifted) reconstruction computes it: x and y are the
    reconstruction sites fed by the pixel's ndc, z the depth they scale the tangent by."""
    out = []
    for pixel in (px, py):
        ndc = pixel_ndc(ir, pixel)
        q = re.findall(r'(?m)^  (%asym\.ssr\.\d+\.)n = f(?:sub|add) fast float ' + re.escape(ndc) + r', %asym\.ssr\.\d+\.c$', ir)
        if len(q) != 1:
            raise ValueError('shifted ndc of %s: %d' % (ndc, len(q)))
        m = re.findall(r'(?m)^  (%\d+) = fmul fast float (%\d+), ' + re.escape(q[0] + 'n') + '$', ir)
        if len(m) != 1:
            raise ValueError('reconstruction from %sn: %d' % (q[0], len(m)))
        out.append(m[0])
    defs = dict(re.findall(r'(?m)^  (%\d+) = (.*)$', ir))
    tangent = lambda v: re.fullmatch(r'extractvalue %dx\.types\.CBufRet\.f32 %\d+, [23]', defs.get(v, ''))
    depths, position = set(), []
    for site, scaled in out:
        m = re.fullmatch(r'fmul fast float (%\d+), (%\d+)', defs[scaled])
        if m:
            # 2.31: the NDC times (depth x tangent)
            a, b = m.groups()
            depths.add(b if tangent(a) else a)
            position.append(site)
            continue
        if not tangent(scaled):
            raise ValueError('tangent product %s' % scaled)
        # 2.5: (NDC x tangent), merged by a phi with the two-halves mode's own, then times the depth
        v = site
        merged = [o for o, d in defs.items() if re.fullmatch(r'phi float .*\[ %s, %%\d+ \].*' % re.escape(v), d)]
        if len(merged) == 1:
            v = merged[0]
        prod = [(o, mm.group(1) if mm.group(2) == v else mm.group(2)) for o, d in defs.items()
                for mm in [re.fullmatch(r'fmul fast float (%\d+), (%\d+)', d)] if mm and v in mm.groups()]
        if len(prod) != 1:
            raise ValueError('depth product of %s: %d' % (v, len(prod)))
        position.append(prod[0][0])
        depths.add(prod[0][1])
    if len(depths) != 1:
        raise ValueError('x and y scale different depths %s' % depths)
    return position[0], position[1], depths.pop()


class Emit:
    def __init__(self, q):
        self.q, self.lines = q, []

    def __call__(self, name, expr):
        self.lines.append('  %s%s = %s' % (self.q, name, expr))
        return self.q + name

    def raw(self, line):
        self.lines.append(line)

    def cb(self, name, handle, row, kind='f32'):
        return self(name, 'call %%dx.types.CBufRet.%s @dx.op.cbufferLoadLegacy.%s(i32 59, %%dx.types.Handle %s, i32 %d)' % (kind, kind, handle, row))

    def ex(self, name, agg, k, kind='%dx.types.CBufRet.f32'):
        return self(name, 'extractvalue %s %s, %d' % (kind, agg, k))

    def f(self, name, op, a, b):
        return self(name, '%s fast float %s, %s' % (op, a, b))

    def mad(self, name, a, b, c):
        return self(name, 'call float @dx.op.tertiary.f32(i32 46, float %s, float %s, float %s)' % (a, b, c))

    def un(self, name, op, a):
        return self(name, 'call float @dx.op.unary.f32(i32 %d, float %s)' % (op, a))

    def bin(self, name, op, a, b):
        return self(name, 'call float @dx.op.binary.f32(i32 %d, float %s, float %s)' % (op, a, b))

    def i(self, name, op, a, b):
        return self(name, '%s i32 %s, %s' % (op, a, b))

    def bits(self, name, a):
        return self(name, 'bitcast float %s to i32' % a)

    def fl(self, name, a):
        return self(name, 'bitcast i32 %s to float' % a)

    def sel(self, name, c, a, b, t='float'):
        return self(name, 'select i1 %s, %s %s, %s %s' % (c, t, a, t, b))

    def both(self, name, a, b):
        return self(name, 'and i1 %s, %s' % (a, b))

    def load(self, name, handle, index):
        l = self(name, 'call %%dx.types.ResRet.i32 @dx.op.bufferLoad.i32(i32 68, %%dx.types.Handle %s, i32 %s, i32 0)' % (handle, index))
        return [self.ex('%s.%d' % (name, j), l, j, '%dx.types.ResRet.i32') for j in range(3)]

    def store(self, handle, index, a, b, c):
        self.raw('  call void @dx.op.bufferStore.i32(i32 69, %%dx.types.Handle %s, i32 %s, i32 0, i32 %s, i32 %s, i32 %s, i32 undef, i8 7)'
                 % (handle, index, a, b, c))


def emit_switch(e, b6):
    """Row 24 (camera, MAGIC) and row 25 (stamp, width, height): the merge is on for this view."""
    r24 = e.cb('r24', b6, CAMERA_ROW)
    cam = [e.ex('c%d' % k, r24, k) for k in range(3)]
    e.ex('tagf', r24, 3); e.bits('tag', e.q + 'tagf')
    on = e('on', 'icmp eq i32 %stag, %d' % (e.q, i32(MERGE_MAGIC)))
    r25 = e.cb('r25', b6, STORE_ROW, 'i32')
    stamp, width, height = (e.ex(n, r25, k, '%dx.types.CBufRet.i32') for k, n in enumerate(('stamp', 'w', 'h')))
    return on, cam, stamp, width, height


def emit_header(e, b6, h_own, cam, stamp, width, height):
    """This pass's ring slot and the LATEST entry (the caller branches here from each tile's first pixel)."""
    d = []
    for row in (8, 9, 10):
        l = e.cb('hr%d' % row, b6, row)
        d += [e.bits('hr%d.%d' % (row, k), e.ex('hr%d.x%d' % (row, k), l, k)) for k in range(3)]
    d += [e.bits('hc%d' % k, cam[k]) for k in range(3)]
    for row in range(4):
        l = e.cb('hp%d' % row, b6, row)
        d += [e.bits('hp%d.%d' % (row, k), e.ex('hp%d.x%d' % (row, k), l, k)) for k in range(4)]
    d += [stamp, width, height, str(i32(MERGE_MAGIC))]
    l = e.cb('h19', b6, PIXEL_OFFSET[0])
    d += [e.bits('ho%d' % k, e.ex('ho%d.x' % k, l, k)) for k in (PIXEL_OFFSET[1], PIXEL_OFFSET[1] + 1)]
    d += ['0', '0']
    assert len(d) == 3 * SLOT
    e.i('hsl', 'and', stamp, str(RING - 1)); base = e.i('hbs', 'mul', e.q + 'hsl', str(SLOT))
    for k in range(SLOT):
        idx = e.i('hi%d' % k, 'add', base, str(k))
        e.store(h_own, idx, d[3 * k], d[3 * k + 1], d[3 * k + 2])
    e.store(h_own, str(LATEST), stamp, str(i32(MERGE_MAGIC)), '0')




def emit_lookup(m, tag, h_other, base, wr, cam, rotation=False, clip_depth=False):
    """The other eye's entry for the point R_E^T v (wr) + c_E, through the camera in ring slot `base`.
    Returns (valid, entry x, y, z, view depth there, header stamp), and with `rotation` that camera's
    world->view rows (9 values, row-major) after them. With `clip_depth` the depth is the projected w instead
    of the view-space z (for a header whose rotation is the identity and projection the full world->clip)."""
    q = m.q
    od = []
    for k in range(SLOT):
        idx = m.i('%si%d' % (tag, k), 'add', base, str(k))
        od += m.load('%se%d' % (tag, k), h_other, idx)
    oR = [m.fl('%sR%d' % (tag, k), od[k]) for k in range(9)]
    oc = [m.fl('%sC%d' % (tag, k), od[9 + k]) for k in range(3)]
    oP = [m.fl('%sP%d' % (tag, k), od[12 + k]) for k in range(16)]
    ostamp, ow, oh = od[28], od[29], od[30]
    magic = m('%smg' % tag, 'icmp eq i32 %s, %d' % (od[31], i32(MERGE_MAGIC)))
    oo = [m.fl('%sO0' % tag, od[32]), m.fl('%sO1' % tag, od[33])]
    w = [m.f('%sw%d' % (tag, k), 'fadd', wr[k], m.f('%sd%d' % (tag, k), 'fsub', cam[k], oc[k])) for k in range(3)]
    o = []
    for k in range(3):
        t = m.f('%so%da' % (tag, k), 'fmul', oR[3 * k + 2], w[2])
        t = m.mad('%so%db' % (tag, k), oR[3 * k + 1], w[1], t)
        o.append(m.mad('%so%d' % (tag, k), oR[3 * k], w[0], t))
    clip = {}
    for row in (0, 1, 3):
        t = m.mad('%sp%da' % (tag, row), oP[4 * row + 2], o[2], oP[4 * row + 3])
        t = m.mad('%sp%db' % (tag, row), oP[4 * row + 1], o[1], t)
        clip[row] = m.mad('%sp%d' % (tag, row), oP[4 * row], o[0], t)
    okw = m('%sokw' % tag, 'fcmp fast ogt float %s, %s' % (clip[3], flt(1e-4)))
    cw = m.sel('%scw' % tag, okw, clip[3], '1.000000e+00')
    inv = m.f('%sinv' % tag, 'fdiv', '1.000000e+00', cw)
    nx = m.f('%snx' % tag, 'fmul', clip[0], inv); ny = m.f('%sny' % tag, 'fmul', clip[1], inv)
    u = m.mad('%su' % tag, nx, flt(0.5), flt(0.5)); v = m.mad('%sv' % tag, ny, flt(-0.5), flt(0.5))
    owf = m('%swf' % tag, 'uitofp i32 %s to float' % ow); ohf = m('%shf' % tag, 'uitofp i32 %s to float' % oh)
    fx = m.mad('%sfx' % tag, u, owf, oo[0]); fy = m.mad('%sfy' % tag, v, ohf, oo[1])
    g = [m('%sg0' % tag, 'fcmp fast oge float %s, 0.000000e+00' % fx), m('%sg1' % tag, 'fcmp fast olt float %s, %s' % (fx, owf)),
         m('%sg2' % tag, 'fcmp fast oge float %s, 0.000000e+00' % fy), m('%sg3' % tag, 'fcmp fast olt float %s, %s' % (fy, ohf))]
    valid = m.both('%sv0' % tag, g[0], g[1]); valid = m.both('%sv1' % tag, valid, g[2]); valid = m.both('%sv2' % tag, valid, g[3])
    valid = m.both('%sv3' % tag, valid, okw); valid = m.both('%sva' % tag, valid, magic)
    wm1 = m.f('%swm' % tag, 'fadd', owf, '-1.000000e+00'); hm1 = m.f('%shm' % tag, 'fadd', ohf, '-1.000000e+00')
    cx = m.bin('%scx' % tag, 36, m.bin('%scx0' % tag, 35, fx, '0.000000e+00'), wm1)
    cy = m.bin('%scy' % tag, 36, m.bin('%scy0' % tag, 35, fy, '0.000000e+00'), hm1)
    qx = m('%sqx' % tag, 'fptoui float %s to i32' % cx); qy = m('%sqy' % tag, 'fptoui float %s to i32' % cy)
    qi = m.i('%sqp' % tag, 'add', m.i('%sqr' % tag, 'mul', qy, ow), qx)
    qi = m.i('%sqh' % tag, 'add', qi, str(HEADER))
    qi = m.sel('%sqi' % tag, valid, qi, '0', 'i32')
    ex, ey, ez = m.load('%sx' % tag, h_other, qi)
    return (valid, ex, ey, ez, clip[3] if clip_depth else o[2], ostamp) + ((oR,) if rotation else ())


def emit_other(m, h_other, cam, wr, rotation=False, clip_depth=False):
    """The other eye's entry for the world point R^T v (wr) + cam: the newest pass's, else one up to MAX_AGE
    passes old looked up through its own pass's camera. Returns (found, entry x, entry y, view depth of the
    point in that camera) and with `rotation` that camera's world->view rows."""
    q = m.q
    latest = m.load('lt', h_other, str(LATEST))
    m('ltok', 'icmp eq i32 %s, %d' % (latest[1], i32(MERGE_MAGIC)))
    m.i('ls', 'and', latest[0], str(RING - 1)); base1 = m.i('lb', 'mul', q + 'ls', str(SLOT))
    va, ax, ay, az, oza, sa, *ra = emit_lookup(m, 'a', h_other, base1, wr, cam, rotation, clip_depth)
    m.both('a1', va, q + 'ltok')
    m('a2', 'icmp eq i32 %s, %s' % (az, latest[0]))           # newest pass
    age = m.i('ag', 'sub', latest[0], az)
    m('a3', 'icmp ule i32 %s, %d' % (age, MAX_AGE)); m('a4', 'icmp ne i32 %s, 0' % age)
    m.both('a5', q + 'a3', q + 'a4'); old = m.both('a6', q + 'a1', q + 'a5')
    # the older entry, through the camera of its own pass
    m.i('os', 'and', az, str(RING - 1)); base2 = m.i('ob', 'mul', q + 'os', str(SLOT))
    vb, bx, by, bz, ozb, sb, *rb = emit_lookup(m, 'b', h_other, base2, wr, cam, rotation, clip_depth)
    m('b1', 'icmp eq i32 %s, %s' % (sb, az)); m('b2', 'icmp eq i32 %s, %s' % (bz, az))
    m.both('b3', vb, q + 'b1'); m.both('b4', q + 'b3', q + 'b2'); okb = m.both('b5', q + 'b4', old)
    oka = m.both('a7', q + 'a1', q + 'a2')
    ox = m.sel('ex', oka, ax, bx, 'i32'); oy = m.sel('ey', oka, ay, by, 'i32'); oz = m.sel('ez', oka, oza, ozb)
    found = m('fd', 'or i1 %s, %s' % (oka, okb))
    if not rotation:
        return found, ox, oy, oz
    return found, ox, oy, oz, [m.sel('oq%d' % k, oka, ra[0][k], rb[0][k]) for k in range(9)]


def emit_merge(m, b6, h_other, cam, vx, vy, vz, r, g, b, conf):
    """The other eye's result for this pixel and the merged colour/confidence (own r, g, b, conf)."""
    q = m.q
    eR = []
    for row in (8, 9, 10):
        l = m.cb('er%d' % row, b6, row)
        eR += [m.ex('er%d.%d' % (row, k), l, k) for k in range(3)]
    wr = []
    for k in range(3):        # R^T v: column k of this eye's rotation
        t = m.f('wr%da' % k, 'fmul', eR[6 + k], vz)
        t = m.mad('wr%db' % k, eR[3 + k], vy, t)
        wr.append(m.mad('wr%d' % k, eR[k], vx, t))
    found, ox, oy, oz = emit_other(m, h_other, cam, wr)
    unhalf = lambda n, v: m(n, 'call float @dx.op.legacyF16ToF32(i32 131, i32 %s)' % v)
    m.i('ur0', 'and', ox, '2047'); m.i('ur1', 'shl', q + 'ur0', '4'); our = unhalf('our', q + 'ur1')
    m.i('ug0', 'lshr', ox, '11'); m.i('ug1', 'and', q + 'ug0', '2047'); m.i('ug2', 'shl', q + 'ug1', '4'); oug = unhalf('oug', q + 'ug2')
    m.i('ub0', 'lshr', ox, '22'); m.i('ub1', 'and', q + 'ub0', '1023'); m.i('ub2', 'shl', q + 'ub1', '5'); oub = unhalf('oub', q + 'ub2')
    m.i('uz0', 'and', oy, '65535'); ouz = unhalf('ouz', q + 'uz0')
    m.i('uc0', 'lshr', oy, '16'); m('uc2', 'uitofp i32 %suc0 to float' % q)
    ouc = m.f('ouc', 'fmul', q + 'uc2', flt(1.0 / 65535.0))
    r26 = m.cb('r26', b6, MODE_ROW)
    m.ex('modef', r26, 0); mode = m.bits('mode', q + 'modef'); tol = m.ex('tol', r26, 1)
    m.f('dz0', 'fsub', ouz, oz); m.un('dz', 6, q + 'dz0')
    m.mad('lim', tol, oz, flt(0.01))
    m('dok', 'fcmp fast olt float %sdz, %slim' % (q, q))
    same = m.both('same', found, q + 'dok')
    m.f('cm', 'fadd', conf, flt(MARGIN))
    m('bet', 'fcmp fast ogt float %s, %scm' % (ouc, q))
    use = m.both('use', same, q + 'bet')
    m.bin('oc1', 35, ouc, flt(1e-6)); m.f('t', 'fdiv', conf, q + 'oc1')
    mixed = []
    for n, own, other in (('r', r, our), ('g', g, oug), ('b', b, oub)):
        m.f('x' + n, 'fsub', own, other)
        mixed.append(m.mad('m' + n, q + 'x' + n, q + 't', other))
    # diagnostics: mode 1 = the pixels that took the other eye's result red; mode 2 = the other eye's result
    # wherever it is the same surface (black elsewhere); mode 3 = this eye's own result; 2 and 3 at confidence 1
    red = m('red', 'icmp eq i32 %s, 1' % mode)
    shown = [m.sel('s' + n, red, v, mv) for n, v, mv in
             (('r', flt(10.0), mixed[0]), ('g', '0.000000e+00', mixed[1]), ('b', '0.000000e+00', mixed[2]))]
    shownc = m.sel('sc', red, '1.000000e+00', ouc)
    res = [m.sel('n' + n, use, v, own) for n, v, own in (('r', shown[0], r), ('g', shown[1], g), ('b', shown[2], b))]
    resc = m.sel('nc', use, shownc, conf)
    m('m2', 'icmp eq i32 %s, 2' % mode); m('m3', 'icmp eq i32 %s, 3' % mode)
    dbg = m('dbg', 'or i1 %sm2, %sm3' % (q, q))
    dv = []
    for n, own, other in (('r', r, our), ('g', g, oug), ('b', b, oub)):
        o2 = m.sel('dq' + n, same, other, '0.000000e+00')
        dv.append(m.sel('dv' + n, q + 'm2', o2, own))
    res = [m.sel('z' + n, dbg, d_, v) for n, d_, v in zip('rgb', dv, res)]
    resc = m.sel('zc', dbg, '1.000000e+00', resc)
    return use, res, resc


def emit_store_entry(m, h_own, px, py, width, height, stamp, r, g, b, conf, vz):
    """One pixel's entry."""
    q = m.q
    big = flt(60000.0)
    m('inx', 'icmp ult i32 %s, %s' % (px, width)); m('iny', 'icmp ult i32 %s, %s' % (py, height))
    m.both('inb', q + 'inx', q + 'iny')
    m.i('row', 'mul', py, width); m.i('pix', 'add', q + 'row', px); m.i('pix2', 'add', q + 'pix', str(HEADER))
    idx = m.sel('idx', q + 'inb', q + 'pix2', '-1', 'i32')
    half = lambda n, v: m(n, 'call i32 @dx.op.legacyF32ToF16(i32 130, float %s)' % v)
    for n, v in (('r', r), ('g', g), ('b', b)):
        m.bin('k' + n, 36, v, big)
        half('h' + n, q + 'k' + n)
    m.i('pr0', 'lshr', q + 'hr', '4'); m.i('pr', 'and', q + 'pr0', '2047')
    m.i('pg0', 'lshr', q + 'hg', '4'); m.i('pg1', 'and', q + 'pg0', '2047'); m.i('pg', 'shl', q + 'pg1', '11')
    m.i('pb0', 'lshr', q + 'hb', '5'); m.i('pb1', 'and', q + 'pb0', '1023'); m.i('pb', 'shl', q + 'pb1', '22')
    m.i('px0', 'or', q + 'pr', q + 'pg'); sx = m.i('sx', 'or', q + 'px0', q + 'pb')
    m.bin('kz', 36, vz, big); half('hz0', q + 'kz'); m.i('hz', 'and', q + 'hz0', '65535')
    m.un('cs', 7, conf); m.mad('c16f', q + 'cs', flt(65535.0), flt(0.5))
    m('c16', 'fptoui float %sc16f to i32' % q); m.i('c16s', 'shl', q + 'c16', '16')
    sy = m.i('sy', 'or', q + 'hz', q + 'c16s')
    m.store(h_own, idx, sx, sy, stamp)


def add_declarations(ir):
    def attr(fn):
        a = re.search(r'(?m)^declare .*@dx\.op\.%s(?:\.[\w.]*)?\(.*\) (#\d+)$' % fn, ir)
        return a.group(1) if a else None
    readnone = attr('unary') or attr('threadId') or attr('groupId')
    writes = attr('textureStore') or attr('storeOutput') or attr('bufferStore') or attr('barrier') or attr('atomicBinOp')
    if not readnone or not writes:
        raise ValueError('no attribute groups to reuse')
    decls = []
    if '@dx.op.bufferStore.i32(' not in ir.split('\ndefine ')[0] and not re.search(r'(?m)^declare void @dx\.op\.bufferStore\.i32', ir):
        decls.append('declare void @dx.op.bufferStore.i32(i32, %%dx.types.Handle, i32, i32, i32, i32, i32, i32, i8) %s' % writes)
    if not re.search(r'(?m)^declare void @dx\.op\.barrier\(', ir):
        decls.append('declare void @dx.op.barrier(i32, i32) %s' % writes)
    for line in ('declare i32 @dx.op.flattenedThreadIdInGroup.i32(i32) %s' % readnone,
                 'declare i32 @dx.op.legacyF32ToF16(i32, float) %s' % readnone,
                 'declare float @dx.op.legacyF16ToF32(i32, i32) %s' % readnone,
                 'declare float @dx.op.binary.f32(i32, float, float) %s' % readnone,
                 'declare float @dx.op.tertiary.f32(i32, float, float, float) %s' % readnone,
                 'declare float @dx.op.unary.f32(i32, float) %s' % readnone):
        name = re.search(r'@[\w.]+', line).group(0)
        if not re.search(r'(?m)^declare [^@]*' + re.escape(name) + r'\(', ir):
            decls.append(line)
    readonly = attr('bufferLoad') or attr('cbufferLoadLegacy') or attr('createHandle')
    for line in ('declare %%dx.types.ResRet.i32 @dx.op.bufferLoad.i32(i32, %%dx.types.Handle, i32, i32) %s' % readonly,
                 'declare %%dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32, %%dx.types.Handle, i32) %s' % readonly,
                 'declare %%dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32, %%dx.types.Handle, i32) %s' % readonly,
                 'declare %%dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32, %%dx.types.Handle, i32, i32, i32, i32, i32, i32, i32) %s' % readonly):
        name = re.search(r'@[\w.]+', line).group(0)
        if not re.search(r'(?m)^declare [^@]*' + re.escape(name) + r'\(', ir):
            decls.append(line)
    # the validator refuses a declaration nothing calls
    decls = [d for d in decls if re.search(r'call [^@\n]*' + re.escape(re.search(r'@[\w.]+', d).group(0)) + r'\(', ir)]
    i = ir.index('\nattributes #')
    return ir[:i] + '\n' + '\n\n'.join(decls) + '\n' + ir[i:]


def add_types(ir, types):
    t = ir.index('\ndefine void @')
    new = ''.join('\n%s = type %s' % (n, d) for n, d in types if not re.search(r'(?m)^' + re.escape(n) + ' = type', ir))
    return ir[:t] + new + ir[t:]


def metadata_lists(ir):
    resources = re.search(r'(?m)^!dx\.resources = !\{(!\d+)\}$', ir).group(1)
    lists = re.search(r'(?m)^%s = !\{(.*)\}$' % re.escape(resources), ir).group(1).split(', ')
    if len(lists) != 4:
        raise ValueError('resource lists %s' % lists)
    return resources, lists


def entries_of(ir, node):
    return re.search(r'(?m)^%s = !\{(.*)\}$' % re.escape(node), ir).group(1).split(', ')


def add_resources(ir, cls, nodes):
    """Append metadata `nodes` (texts with {id}) to resource list `cls` (0 SRV, 1 UAV, 2 CB); returns ir and
    the ids given."""
    resources, lists = metadata_lists(ir)
    top = max(int(x) for x in re.findall(r'(?m)^!(\d+) = ', ir))
    names = ['!%d' % (top + 1 + k) for k in range(len(nodes) + 1)]
    if lists[cls] == 'null':
        existing, ids = [], []
        lists[cls] = names[-1]
        ir = re.sub(r'(?m)^%s = !\{.*\}$' % re.escape(resources), lambda _m: '%s = !{%s}' % (resources, ', '.join(lists)), ir, count=1)
        list_node, create = names[-1], True
    else:
        existing = entries_of(ir, lists[cls])
        ids = [int(re.search(r'(?m)^%s = !\{i32 (\d+),' % re.escape(x), ir).group(1)) for x in existing]
        list_node, create = lists[cls], False
    first = max(ids) + 1 if ids else 0
    given = list(range(first, first + len(nodes)))
    texts = ['%s = %s' % (names[k], n.format(id=given[k])) for k, n in enumerate(nodes)]
    all_entries = existing + names[:len(nodes)]
    if create:
        texts.append('%s = !{%s}' % (list_node, ', '.join(all_entries)))
    else:
        ir = re.sub(r'(?m)^%s = !\{.*\}$' % re.escape(list_node), lambda _m: '%s = !{%s}' % (list_node, ', '.join(all_entries)), ir, count=1)
    ir = ir.rstrip('\n') + '\n' + '\n'.join(texts) + '\n'
    return ir, given


def store_metadata(ir):
    """u16 / u17 as RWStructuredBuffer<uint3>."""
    top = max(int(x) for x in re.findall(r'(?m)^!(\d+) = ', ir))
    stride = '!%d' % (top + 1)
    ir = ir.rstrip('\n') + '\n%s = !{i32 1, i32 %d}\n' % (stride, STRIDE)
    node = lambda slot: ('!{{i32 {id}, ' + STORE_TYPE + '* undef, !"", i32 0, i32 ' + str(slot) +
                         ', i32 1, i32 12, i1 false, i1 false, i1 false, ' + stride + '}}')
    ir, ids = add_resources(ir, 1, [node(OWN_SLOT), node(OTHER_SLOT)])
    return add_types(ir, [(STORE_TYPE, '{ <3 x i32> }')]), ids


def grow_b6_to(ir, target_bytes):
    _, lists = metadata_lists(ir)
    grown = 0
    for x in entries_of(ir, lists[2]):
        mm = re.search(r'(?m)^(%s = !\{i32 \d+, [^,]+\* undef, !"", i32 0, i32 6, i32 1, i32 )(\d+)(, null\})$' % re.escape(x), ir)
        if mm:
            cur = int(mm.group(2))
            if cur < 384 or cur > target_bytes:
                raise ValueError('b6 is %d bytes (expected <= %d)' % (cur, target_bytes))
            new_sz = max(cur, target_bytes)
            ir = ir[:mm.start()] + mm.group(1) + str(new_sz) + mm.group(3) + ir[mm.end():]
            grown += 1
    if grown != 1:
        raise ValueError('b6 metadata entries: %d' % grown)
    return ir


def grow_b6(ir):
    _, lists = metadata_lists(ir)
    grown = 0
    for x in entries_of(ir, lists[2]):
        mm = re.search(r'(?m)^(%s = !\{i32 \d+, [^,]+\* undef, !"", i32 0, i32 6, i32 1, i32 )(\d+)(, null\})$' % re.escape(x), ir)
        if mm:
            if int(mm.group(2)) > BLOCK_BYTES or int(mm.group(2)) < BLOCK_BYTES - 64:
                raise ValueError('b6 is %s bytes' % mm.group(2))
            ir = ir[:mm.start()] + mm.group(1) + str(BLOCK_BYTES) + mm.group(3) + ir[mm.end():]
            grown += 1
    if grown != 1:
        raise ValueError('b6 metadata entries: %d' % grown)
    return ir


def header_split(lines, entry, px, py):
    """Where the header code goes: the end of the block that defines the later of the pixel's x and y -- the entry
    block in 2.31; 2.5 computes x behind its two-halves phi. That block's branch moves into asym.mg.go, so the
    phis naming the block as their predecessor name asym.mg.go instead (in `lines`). Returns the branch's line."""
    at = max(next(i for i in range(entry, len(lines)) if lines[i].startswith('  %s = ' % v)) for v in (px, py))
    head = at
    while head > entry and not lines[head].startswith('; <label>:'):
        head -= 1
    label = '%0' if head == entry else '%' + lines[head].split()[1].split(':')[1]
    term = next(i for i in range(at, len(lines)) if lines[i].startswith('  br '))
    for i, l in enumerate(lines):
        if ' = phi ' in l:
            lines[i] = re.sub(re.escape(label) + r' \]', '%asym.mg.go ]', l)
    return term


def wide_merge(ir):
    """The trace: header and own entry into u16, the merge from u17 before the colour/confidence stores."""
    stores = [m for m in STORE.finditer(ir) if '%' in m.group(4)]
    if len(stores) != 2:
        raise ValueError('expected the colour and confidence stores, found %d' % len(stores))
    colour, confidence = stores
    if not (colour.group(4) == colour.group(7) and len({colour.group(i) for i in (4, 5, 6)}) == 3 and
            len({confidence.group(i) for i in (4, 5, 6, 7)}) == 1 and colour.group(2, 3) == confidence.group(2, 3)):
        raise ValueError('stores are not colour (r, g, b, r) then confidence (c, c, c, c)')
    px, py = colour.group(2), colour.group(3)
    r, g, b, conf = colour.group(4), colour.group(5), colour.group(6), confidence.group(4)
    vx, vy, vz = view_position(ir, px, py)
    b6 = cbv_handle(ir, 6)
    lines = ir.split('\n')
    at = lambda m: ir.count('\n', 0, m.start())
    first = at(colour)
    if at(confidence) != first + 1:
        raise ValueError('colour and confidence stores are not adjacent')
    head = first
    while not lines[head].startswith('; <label>:'):
        head -= 1
    final = '%' + lines[head].split()[1].split(':')[1]
    if not lines[first + 2].startswith('  br label %'):
        raise ValueError('final block does not end after the stores: %s' % lines[first + 2])
    if re.search(r'\[ [^\]]+, %s \]' % re.escape(final), ir):
        raise ValueError('a phi takes a value from the final block %s' % final)
    entry = next(i for i, l in enumerate(lines) if l.startswith('define void @cs_main_()'))
    term = header_split(lines, entry, px, py)
    if re.search(r'@dx\.op\.bufferStore|legacyF16ToF32|legacyF32ToF16', ir):
        raise ValueError('already uses the ops this adds')
    q, lab = '%asym.mg.', 'asym.mg.'
    ir_, ids = store_metadata(ir)
    handles = ['  %sh2 = call %%dx.types.Handle @dx.op.createHandle(i32 57, i8 1, i32 %d, i32 %d, i1 false)' % (q, ids[0], OWN_SLOT),
               '  %sh3 = call %%dx.types.Handle @dx.op.createHandle(i32 57, i8 1, i32 %d, i32 %d, i1 false)' % (q, ids[1], OTHER_SLOT)]
    h2, h3 = q + 'h2', q + 'h3'
    e = Emit(q)
    on, cam, stamp, width, height = emit_switch(e, b6)
    e.i('tx', 'and', px, '31'); e.i('ty', 'and', py, '31'); e.i('txy', 'or', q + 'tx', q + 'ty')
    e('corner', 'icmp eq i32 %stxy, 0' % q)
    e.both('hw', on, q + 'corner')
    e.raw('  br i1 %shw, label %%%shdr, label %%%sgo' % (q, lab, lab)); e.raw(''); e.raw('%shdr:' % lab)
    emit_header(e, b6, h2, cam, stamp, width, height)
    e.raw('  br label %%%sgo' % lab); e.raw(''); e.raw('%sgo:' % lab)
    m = Emit(q)
    m.raw('  br i1 %s, label %%%sm1, label %%%sm9' % (on, lab, lab)); m.raw(''); m.raw('%sm1:' % lab)
    emit_store_entry(m, h2, px, py, width, height, stamp, r, g, b, conf, vz)
    use, res, resc = emit_merge(m, b6, h3, cam, vx, vy, vz, r, g, b, conf)
    m.raw('  br label %%%sm9' % lab); m.raw(''); m.raw('%sm9:' % lab)
    fin = [m('f' + n, 'phi float [ %s, %s ], [ %s, %%%sm1 ]' % (own, final, new, lab)) for n, own, new in
           (('r', r, res[0]), ('g', g, res[1]), ('b', b, res[2]), ('c', conf, resc))]
    lines[first] = lines[first].replace('float %s, float %s, float %s, float %s, i8 15' % (r, g, b, r),
                                        'float %s, float %s, float %s, float %s, i8 15' % (fin[0], fin[1], fin[2], fin[0]))
    lines[first + 1] = lines[first + 1].replace('float %s, float %s, float %s, float %s, i8 15' % ((conf,) * 4),
                                                'float %s, float %s, float %s, float %s, i8 15' % ((fin[3],) * 4))
    lines[first:first] = m.lines
    lines[term:term] = e.lines
    lines[entry + 1:entry + 1] = handles
    ir = '\n'.join(lines)
    # metadata on the edited text: the same additions store_metadata made on the copy
    ir, _ = store_metadata(ir)
    return add_declarations(grow_b6(ir)), 1


PLANAR = 0x057c1b9099263e6d     # ScreenSpacePlanarReflections: one trace per pixel, its temporal blend inline


def planar_merge(ir):
    """The planar trace: the same merge, on the ray's own result before the shader's own temporal blend.

    The planar trace has no tile lists: every pixel with depth traces, and the block after the march takes
    the hit (colour and confidence, four phis: zero on every miss path) through a history blend into the two
    stores. The merge goes between the phis and that blend, so each eye's history accumulates the merged
    result and its store keeps the ray's own."""
    stores = [m for m in STORE.finditer(ir) if '%' in m.group(4)]
    if len(stores) != 2:
        raise ValueError('expected the colour and confidence stores, found %d' % len(stores))
    colour, confidence = stores
    if colour.group(2, 3) != confidence.group(2, 3):
        raise ValueError('the stores write different pixels')
    px, py = colour.group(2), colour.group(3)
    vx, vy, vz = view_position(ir, px, py)
    b6 = cbv_handle(ir, 6)
    lines = ir.split('\n')
    first = ir.count('\n', 0, colour.start())
    clamped = lambda v: re.search(r'@dx\.op\.binary\.f32\(i32 36, float %s, float 3\.200000e\+01\)' % re.escape(v), ir)
    # the hit block: the nearest block before the stores that opens with the hit's phis -- the stores' own block
    # in 2.31; 2.5 branches on its two-halves mode in between (the blocks that follow it then name asym.mg.m9,
    # where the rest of the hit block moves, as their predecessor)
    head = first
    while True:
        while not lines[head].startswith('; <label>:'):
            head -= 1
        phis, k = [], head + 1
        while ' = phi ' in lines[k]:
            phis.append(re.match(r'  (%\d+) = phi ', lines[k]).group(1))
            k += 1
        if len(phis) == 4 and len([v for v in phis if clamped(v)]) == 3:
            break
        if not any(clamped(v) for v in phis) and head > 0:
            head -= 1
            continue
        raise ValueError('expected the hit colour (3) and confidence phis, found %s' % phis)
    block = '%' + lines[head].split()[1].split(':')[1]
    body = k
    colours = [v for v in phis if clamped(v)]
    r, g, b = colours
    conf = next(v for v in phis if v not in colours)
    for i in range(body, len(lines)):
        if ' = phi ' in lines[i]:
            lines[i] = re.sub(re.escape(block) + r' \]', '%asym.mg.m9 ]', lines[i])
    entry = next(i for i, l in enumerate(lines) if l.startswith('define void @cs_main_()'))
    term = header_split(lines, entry, px, py)
    if re.search(r'@dx\.op\.bufferStore|legacyF16ToF32|legacyF32ToF16', ir):
        raise ValueError('already uses the ops this adds')
    q, lab = '%asym.mg.', 'asym.mg.'
    _, ids = store_metadata(ir)
    handles = ['  %sh2 = call %%dx.types.Handle @dx.op.createHandle(i32 57, i8 1, i32 %d, i32 %d, i1 false)' % (q, ids[0], OWN_SLOT),
               '  %sh3 = call %%dx.types.Handle @dx.op.createHandle(i32 57, i8 1, i32 %d, i32 %d, i1 false)' % (q, ids[1], OTHER_SLOT)]
    h2, h3 = q + 'h2', q + 'h3'
    e = Emit(q)
    on, cam, stamp, width, height = emit_switch(e, b6)
    e.i('tx', 'and', px, '31'); e.i('ty', 'and', py, '31'); e.i('txy', 'or', q + 'tx', q + 'ty')
    e('corner', 'icmp eq i32 %stxy, 0' % q)
    e.both('hw', on, q + 'corner')
    e.raw('  br i1 %shw, label %%%shdr, label %%%sgo' % (q, lab, lab)); e.raw(''); e.raw('%shdr:' % lab)
    emit_header(e, b6, h2, cam, stamp, width, height)
    e.raw('  br label %%%sgo' % lab); e.raw(''); e.raw('%sgo:' % lab)
    m = Emit(q)
    m.raw('  br i1 %s, label %%%sm1, label %%%sm9' % (on, lab, lab)); m.raw(''); m.raw('%sm1:' % lab)
    emit_store_entry(m, h2, px, py, width, height, stamp, r, g, b, conf, vz)
    use, res, resc = emit_merge(m, b6, h3, cam, vx, vy, vz, r, g, b, conf)
    m.raw('  br label %%%sm9' % lab); m.raw(''); m.raw('%sm9:' % lab)
    fin = {}
    for n, own, new in (('r', r, res[0]), ('g', g, res[1]), ('b', b, res[2]), ('c', conf, resc)):
        fin[own] = m('f' + n, 'phi float [ %s, %s ], [ %s, %%%sm1 ]' % (own, block, new, lab))
    rename = re.compile('(?:' + '|'.join(re.escape(v) for v in fin) + r')(?![\w.])')
    tail = [rename.sub(lambda x: fin[x.group(0)], l) for l in lines[body:]]
    lines = lines[:body] + m.lines + tail
    lines[term:term] = e.lines
    lines[entry + 1:entry + 1] = handles
    ir = '\n'.join(lines)
    ir, _ = store_metadata(ir)
    ir = add_types(ir, [('%dx.types.ResRet.i32', '{ i32, i32, i32, i32, i32 }'), ('%dx.types.CBufRet.i32', '{ i32, i32, i32, i32 }')])
    return add_declarations(grow_b6(ir)), 1


HALVES_ROW = 32                 # b0 GlobalShaderConsts: .x the two-halves (side by side) mode
EYE_KIND_ROW = 40               # b6: .w the eye the block was built for (2 = right, the right half of the frame)


def eye_half_exit(ir):
    """The planar trace in the engine's side-by-side mode: each thread outside the dispatch's own eye leaves at once.

    Game 2.5 dispatches the trace once per eye, each with that eye's block and each over the WHOLE frame
    (ScreenSpacePlanarReflections work, sub_14077D450: groups = ceil(width / 8) for both). The shader folds the
    thread's x into its half and builds the ray with the block's camera, so the first dispatch traced both halves
    with the left eye's camera and the second traced them both again with the right eye's: the left eye's water
    showed the right eye's reflection, laid out in the right eye's window. A thread in the other eye's half now
    returns before it reads or writes anything; the half it leaves is the other dispatch's. Off the two-halves
    mode nothing changes. A shader without the mode (2.31) is left as it is."""
    b0 = cbv_handle(ir, 0)
    b6 = cbv_handle(ir, 6)
    fold = re.search(r'(?m)^  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, '
                     r'%dx\.types\.Handle ' + re.escape(b0) + r', i32 ' + str(HALVES_ROW) + r'\)', ir)
    if not fold:
        return ir, 0
    kind = re.search(r'(?m)^  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, '
                     r'%dx\.types\.Handle ' + re.escape(b6) + r', i32 ' + str(EYE_KIND_ROW) + r'\)[^\n]*\n'
                     r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \1, 3\n  %\d+ = icmp eq i32 \2, 2\n', ir)
    if not kind:
        raise ValueError('the two-halves mode without the eye test on b6 row %d.w' % EYE_KIND_ROW)
    # the fold itself: x >= the frame width (a b6 row's .x) / 2 -> x - that
    half = re.search(r'(?m)^  (%\d+) = call %dx\.types\.CBufRet\.f32 @dx\.op\.cbufferLoadLegacy\.f32\(i32 59, '
                     r'%dx\.types\.Handle ' + re.escape(b6) + r', i32 (\d+)\)[^\n]*\n  (%\d+) = extractvalue %dx\.types\.CBufRet\.f32 \1, 0\n'
                     r'  (%\d+) = fmul fast float \3, 5\.000000e-01\n  %\d+ = fcmp fast oge float (%\d+), \4\n', ir)
    if not half:
        raise ValueError('the two-halves mode without the fold of x')
    width_row = int(half.group(2))
    tx = re.search(r'(?m)^  ' + re.escape(half.group(5)) + r' = uitofp i32 (%\d+) to float$', ir)
    ty = re.search(r'(?m)^  (%\d+) = call i32 @dx\.op\.threadId\.i32\(i32 93, i32 1\)', ir)
    if not tx or not ty:
        raise ValueError('the fold does not take the thread id')
    if not re.search(r'(?m)^  ' + re.escape(tx.group(1)) + r' = call i32 @dx\.op\.threadId\.i32\(i32 93, i32 0\)', ir):
        # 2.51 planar SSR already dispatches one eye's half and offsets right-eye x by +(W >> 1): no exit needed.
        if re.search(r'(?m)^  ' + re.escape(tx.group(1)) + r' = fptoui float %\d+ to i32$', ir):
            return ir, 0
        raise ValueError('the fold does not take the thread id')
    lines = ir.split('\n')
    exits = [i for i, l in enumerate(lines) if l == '  ret void']
    if len(exits) != 1 or not lines[exits[0] - 1].startswith('; <label>:'):
        raise ValueError('expected one exit block holding only its return')
    out = '%' + lines[exits[0] - 1].split()[1].split(':')[1]
    at = next(i for i, l in enumerate(lines) if l.startswith('  %s = ' % ty.group(1)))
    q, lab = '%asym.eh.', 'asym.eh.'
    code = [
        '  %smode = call %%dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %%dx.types.Handle %s, i32 %d)' % (q, b0, HALVES_ROW),
        '  %son = extractvalue %%dx.types.CBufRet.i32 %smode, 0' % (q, q),
        '  %ssbs = icmp ne i32 %son, 0' % (q, q),
        '  %seye = call %%dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %%dx.types.Handle %s, i32 %d)' % (q, b6, EYE_KIND_ROW),
        '  %skind = extractvalue %%dx.types.CBufRet.i32 %seye, 3' % (q, q),
        '  %sright = icmp eq i32 %skind, 2' % (q, q),
        '  %ssize = call %%dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %%dx.types.Handle %s, i32 %d)' % (q, b6, width_row),
        '  %swidth = extractvalue %%dx.types.CBufRet.f32 %ssize, 0' % (q, q),
        '  %shalf = fmul fast float %swidth, 5.000000e-01' % (q, q),
        '  %sx = uitofp i32 %s to float' % (q, tx.group(1)),
        '  %sinright = fcmp fast oge float %sx, %shalf' % (q, q, q),
        '  %sother = xor i1 %sinright, %sright' % (q, q, q),
        '  %sskip = and i1 %ssbs, %sother' % (q, q, q),
        '  br i1 %sskip, label %s, label %%%sgo' % (q, out, lab),
        '',
        '%sgo:' % lab,
    ]
    lines[at + 1:at + 1] = code
    # the entry's own terminator now ends asym.eh.go: phis that named the entry name it instead
    for i, l in enumerate(lines):
        if ' = phi ' in l:
            lines[i] = re.sub(r'%0 \]', '%asym.eh.go ]', l)
    return '\n'.join(lines), 1


def fill_merge(ir):
    """The tiles without coarse hits (the engine only zeroes their confidence): the other eye's result where
    it has one. The twin declares what the trace before it left bound -- depth t1, colour u0, b6, b12 -- and
    rebuilds the pixel's view position as the trace does (depth linearised by b12 rows 25-26, the shifted
    reconstruction of asym_ssr)."""
    m0 = re.search(r'(?m)^  call void @dx\.op\.textureStore\.f32\(i32 67, %dx\.types\.Handle (%\d+), i32 (%\d+), i32 (%\d+), i32 undef, '
                   r'float 0\.000000e\+00, float 0\.000000e\+00, float 0\.000000e\+00, float 0\.000000e\+00, i8 15\)', ir)
    if not m0 or len(re.findall(r'@dx\.op\.textureStore\.f32\(i32 67', ir)) != 1:
        raise ValueError('expected the one confidence clear')
    conf_handle, px, py = m0.groups()
    _, lists = metadata_lists(ir)
    if entries_of(ir, lists[1]) and len(entries_of(ir, lists[1])) != 1:
        raise ValueError('expected one UAV')
    q, lab = '%asym.mg.', 'asym.mg.'
    # 2.5's clear reads b6 itself (and b0, for its two-halves mode): that declaration is grown and used
    own_b6 = [h for h, r in HANDLE.findall(ir) if int(r) == 6]
    if len(own_b6) > 1:
        raise ValueError('b6 handles: %d' % len(own_b6))
    types = ([] if own_b6 else [('%hostlayout.SsrMergeBlock', '{ [%d x <4 x float>] }' % (BLOCK_BYTES // 16))]) + [
             ('%hostlayout.SsrMergePixel', '{ [99 x <4 x float>] }'),
             ('%"class.Texture2D<float>"', '{ float, %"class.Texture2D<float>::mips_type" }'),
             ('%"class.Texture2D<float>::mips_type"', '{ i32 }'),
             ('%"class.RWTexture2D<vector<float, 3> >"', '{ <3 x float> }'),
             ('%dx.types.CBufRet.f32', '{ float, float, float, float }'), ('%dx.types.CBufRet.i32', '{ i32, i32, i32, i32 }'),
             ('%dx.types.ResRet.f32', '{ float, float, float, float, i32 }')]
    mips = types[-6]
    ir = add_types(ir, [mips] + [t for t in types if t is not mips])
    top = max(int(x) for x in re.findall(r'(?m)^!(\d+) = ', ir))
    f32 = '!%d' % (top + 1)
    ir = ir.rstrip('\n') + '\n%s = !{i32 0, i32 9}\n' % f32
    pixel_cb = '!{{i32 {id}, %hostlayout.SsrMergePixel* undef, !"", i32 0, i32 12, i32 1, i32 1584, null}}'
    if own_b6:
        ir, (cb12,) = add_resources(ir, 2, [pixel_cb])
    else:
        ir, (cb6, cb12) = add_resources(ir, 2, ['!{{i32 {id}, %hostlayout.SsrMergeBlock* undef, !"", i32 0, i32 6, i32 1, i32 '
                                               + str(BLOCK_BYTES) + ', null}}', pixel_cb])
    ir, (sdepth,) = add_resources(ir, 0, ['!{{i32 {id}, %"class.Texture2D<float>"* undef, !"", i32 0, i32 1, i32 1, i32 2, i32 0, ' + f32 + '}}'])
    ir, (ucol,) = add_resources(ir, 1, ['!{{i32 {id}, %"class.RWTexture2D<vector<float, 3> >"* undef, !"", i32 0, i32 0, i32 1, i32 2, i1 false, i1 false, i1 false, ' + f32 + '}}'])
    ir, ids = store_metadata(ir)
    handles = ([] if own_b6 else ['  %sb6 = call %%dx.types.Handle @dx.op.createHandle(i32 57, i8 2, i32 %d, i32 6, i1 false)' % (q, cb6)]) + [
               '  %sb12 = call %%dx.types.Handle @dx.op.createHandle(i32 57, i8 2, i32 %d, i32 12, i1 false)' % (q, cb12),
               '  %st1 = call %%dx.types.Handle @dx.op.createHandle(i32 57, i8 0, i32 %d, i32 1, i1 false)' % (q, sdepth),
               '  %su0 = call %%dx.types.Handle @dx.op.createHandle(i32 57, i8 1, i32 %d, i32 0, i1 false)' % (q, ucol),
               '  %sh2 = call %%dx.types.Handle @dx.op.createHandle(i32 57, i8 1, i32 %d, i32 %d, i1 false)' % (q, ids[0], OWN_SLOT),
               '  %sh3 = call %%dx.types.Handle @dx.op.createHandle(i32 57, i8 1, i32 %d, i32 %d, i1 false)' % (q, ids[1], OTHER_SLOT)]
    b6, b12, t1, u0, h3 = own_b6[0] if own_b6 else q + 'b6', q + 'b12', q + 't1', q + 'u0', q + 'h3'
    # the block the clear is in: the entry in 2.31, after the two-halves phi in 2.5
    lines = ir.split('\n')
    store = next(i for i, x in enumerate(lines) if x.startswith('  call void @dx.op.textureStore.f32(i32 67'))
    head = store
    while head > 0 and not lines[head].startswith(('; <label>:', 'define void @cs_main_()')):
        head -= 1
    clear = '%0' if lines[head].startswith('define ') else '%' + lines[head].split()[1].split(':')[1]
    m = Emit(q)
    on, cam, stamp, width, height = emit_switch(m, b6)
    m.raw('  br i1 %s, label %%%sm1, label %%%sm9' % (on, lab, lab)); m.raw(''); m.raw('%sm1:' % lab)
    l = m('dl', 'call %%dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32 66, %%dx.types.Handle %s, i32 0, i32 %s, i32 %s, i32 undef, i32 undef, i32 undef, i32 undef)' % (t1, px, py))
    depth = m.ex('dd', l, 0, '%dx.types.ResRet.f32')
    r26 = m.cb('s26', b12, 26); r25 = m.cb('s25', b12, 25)
    a = m.mad('z0', m.ex('s26x', r26, 0), depth, m.ex('s26y', r26, 1))
    a = m.mad('z1', a, m.ex('s25x', r25, 0), m.ex('s25y', r25, 1))
    a = m.bin('z2', 35, a, flt(1e-7))
    vz = m.f('vz', 'fdiv', '1.000000e+00', a)
    r16, r17, r19 = m.cb('k16', b6, PIXEL_SCALE_ROW), m.cb('k17', b6, TANGENT_ROW), m.cb('k19', b6, PIXEL_OFFSET[0])
    r0, r1, r3 = m.cb('k0', b6, 0), m.cb('k1', b6, 1), m.cb('k3', b6, 3)
    w3 = m.ex('k3z', r3, 2)
    okw = m('k3ok', 'fcmp fast one float %s, 0.000000e+00' % w3)
    view = []
    for axis, pix in ((0, px), (1, py)):
        n = m('pf%d' % axis, 'uitofp i32 %s to float' % pix)
        n = m.f('ph%d' % axis, 'fadd', n, '5.000000e-01')
        n = m.f('pc%d' % axis, 'fsub', n, m.ex('off%d' % axis, r19, PIXEL_OFFSET[1] + axis))
        n = m.mad('pn%d' % axis, n, m.ex('sc%d' % axis, r16, 2 + axis), '-1.000000e+00')
        c = m.f('sq%d' % axis, 'fdiv', m.ex('sh%d' % axis, r0 if axis == 0 else r1, 2), w3)
        c = m.sel('sk%d' % axis, okw, c, '0.000000e+00')
        n = m.f('sn%d' % axis, 'fsub' if axis == 0 else 'fadd', n, c)
        t = m.f('tz%d' % axis, 'fmul', vz, m.ex('tan%d' % axis, r17, 2 + axis))
        view.append(m.f('v%d' % axis, 'fmul', t, n))
    zero = '0.000000e+00'
    use, res, resc = emit_merge(m, b6, h3, cam, view[0], view[1], vz, zero, zero, zero, zero)
    # the tile writes that it found nothing, for the other eye's next pass: no stale entries
    emit_store_entry(m, q + 'h2', px, py, width, height, stamp, zero, zero, zero, zero, vz)
    wr = m('wrc', 'or i1 %s, %sdbg' % (use, q))
    m.raw('  br i1 %s, label %%%sw1, label %%%sm9' % (wr, lab, lab)); m.raw(''); m.raw('%sw1:' % lab)
    m.raw('  call void @dx.op.textureStore.f32(i32 67, %%dx.types.Handle %s, i32 %s, i32 %s, i32 undef, float %s, float %s, float %s, float %s, i8 15)'
          % (u0, px, py, res[0], res[1], res[2], res[0]))
    m.raw('  br label %%%sm9' % lab); m.raw(''); m.raw('%sm9:' % lab)
    fc = m('fc', 'phi float [ 0.000000e+00, %s ], [ 0.000000e+00, %%%sm1 ], [ %s, %%%sw1 ]' % (clear, lab, resc, lab))
    lines[store] = lines[store].replace('float 0.000000e+00, float 0.000000e+00, float 0.000000e+00, float 0.000000e+00, i8 15',
                                        'float %s, float %s, float %s, float %s, i8 15' % ((fc,) * 4))
    entry = next(i for i, x in enumerate(lines) if x.startswith('define void @cs_main_()'))
    lines[store:store] = m.lines
    lines[entry + 1:entry + 1] = handles
    ir = '\n'.join(lines)
    return add_declarations(grow_b6(ir) if own_b6 else ir), 1


EYE_INVERSE_ROWS = (85, 105)    # b12 pixel -> world per eye (2.51, +4 from 2.5): (u W, v H, depth, 1) as a row vector (u eye-local)
EYE_FORWARD_ROWS = (97, 117)    # b12 world -> clip per eye (2.51, +4 from 2.5), rows x, y, z, w


def stereo_cross(ir):
    """ENGINE STEREO (render feature 98): the trace runs once per eye (b6 row 40.w = 2 for the right one) with the
    engine's two-halves mode on (b0 row 32.x): each ray marches in its eye's own picture and stops where it leaves
    it (|uv - 0.5| < 0.5), and a hit fades out towards the picture's edges. At the inner edges the other eye still
    sees what the ray would hit, so the eyes' reflections disagree there. A step past this eye's inner edge is
    continued in the other eye: the march is a straight line in this eye's screen (u, v, depth) = start + s step,
    the eye's inverse (b12 rows 81-84 / 101-104) takes that line to homogeneous world points affinely in s, and the
    other eye's world->clip rows (93-96 / 113-116) to its clip space -- still affine in s, so per sample its
    (x, y, w) is a multiply-add from the ray's start and step there (the eyes share the depth row: the sample's
    depth is the same). A sample that crossed reads the other eye's half; a hit there takes its motion, colour
    and material test from that eye's half too, and every hit's edge fade is the better of the two eyes'. First-
    person pixels and the usual (one-picture) trace keep the engine's march."""
    D = dict(re.findall(r'(?m)^  (%[\w.]+) = (.*)$', ir))
    lines = ir.split('\n')

    def line_of(val):
        return next(i for i, l in enumerate(lines) if l.startswith('  %s = ' % val))

    def label_line(lab):
        return next(i for i, l in enumerate(lines) if l.startswith('; <label>:%s ' % lab.lstrip('%')))

    def block_of(i):
        while not lines[i].startswith('; <label>:'):
            i -= 1
        return '%' + lines[i].split()[1].split(':')[1]

    def op(val, pattern):
        m = re.fullmatch(pattern, D.get(val, ''))
        if not m:
            raise ValueError('%s is not %s: %s' % (val, pattern, D.get(val)))
        return m.groups()

    def uses(val, lo=0, hi=None):
        pat = re.compile(re.escape(val) + r'(?![\w.])')
        return [i for i in range(lo, len(lines) if hi is None else hi) if pat.search(lines[i]) and not lines[i].startswith('  %s = ' % val)]

    def sub(i, old, new):
        lines[i] = re.sub(re.escape(old) + r'(?![\w.])', new, lines[i])

    def cbrow(handle, row, kind='f32'):
        pat = r'call %%dx\.types\.CBufRet\.%s @dx\.op\.cbufferLoadLegacy\.%s\(i32 59, %%dx\.types\.Handle %s, i32 %d\).*' % (kind, kind, re.escape(handle), row)
        return [k for k, v in D.items() if re.fullmatch(pat, v)]

    def extract(agg, k, kind='i32'):
        return [x for x, v in D.items() if v == 'extractvalue %%dx.types.CBufRet.%s %s, %d' % (kind, agg, k)]

    V = r'(%[\w.]+)'
    FADD, FMUL = r'fadd fast float %s, %s' % (V, V), r'fmul fast float %s, %s' % (V, V)
    A = r'(%[\w.]+|0x[0-9A-F]+|-?[0-9.]+e[+-][0-9]+)'
    FMULC = r'fmul fast float %s, %s' % (A, A)
    b0, b6, b12 = cbv_handle(ir, 0), cbv_handle(ir, 6), cbv_handle(ir, 12)
    # two-halves mode, the eye, first person
    two = [c for r in cbrow(b0, 32, 'i32') for e in extract(r, 0) for c, v in D.items() if v == 'icmp ne i32 %s, 0' % e]
    right = [c for r in cbrow(b6, 40, 'i32') for e in extract(r, 3) for c, v in D.items() if v == 'icmp eq i32 %s, 2' % e]
    if not two or len(right) < 2:
        return ir, 0                                   # no two-halves march (the Low trace maps only its pixel)
    two, right = min(two, key=line_of), min(right, key=line_of)
    r16 = [x for r in cbrow(b6, 16) for x in extract(r, 0, 'f32')]
    fpp = [m.group(1) for k, v in D.items() for m in [re.fullmatch(r'select i1 %s, float %s, float %%[\w.]+' % (V, V), v)] if m and m.group(2) in r16]
    if len(set(fpp)) != 1:
        raise ValueError('no first-person projection select')
    fpp = fpp[0]
    # the march: its step counter (+4 up to 128; Insane's limit is a constant and its add has no nuw nsw), the
    # header's u, v, depth phis and their start / step
    ADD = r'add (?:nuw )?(?:nsw )?i32 %s, ' % V
    inc = [k for k, v in D.items() if re.fullmatch(ADD + '[2-9]', v) and any(
        re.fullmatch(r'icmp ult i32 %s, %s' % (re.escape(k), r'(\d+|%[\w.]+)'), vv) for vv in D.values())]
    if len(inc) != 1:
        raise ValueError('march counter: %d' % len(inc))
    counter, per = op(inc[0], ADD + r'(\d+)')
    header = block_of(line_of(counter))
    hl = label_line(header)
    pre = (re.fullmatch(r'phi i32 \[ 0, (%%\d+) \], \[ %s, %%\d+ \]' % re.escape(inc[0]), D[counter])
           or re.fullmatch(r'phi i32 \[ %s, %%\d+ \], \[ 0, (%%\d+) \]' % re.escape(inc[0]), D[counter]))
    if not pre:
        raise ValueError('march counter phi %s' % D[counter])
    pre = pre.group(1)
    hphis = []
    i = hl + 1
    while ' = phi ' in lines[i]:
        m = re.match(r'  (%[\w.]+) = phi float .*\[ (%[\w.]+), ' + re.escape(pre) + r' \]', lines[i])
        if m:
            hphis.append(m.groups())
        i += 1
    starts, inits = {}, {}
    for phi, init in hphis:
        inits[phi] = init
        a, b = op(init, FADD)
        mul = a if D[a].startswith('fmul') else b
        base = b if mul == a else a
        d, s0 = op(mul, FMUL)
        starts[phi] = (base, d, s0)
    s0s = {v[2] for v in starts.values()}
    if len(starts) != 3 or len(s0s) != 1:
        raise ValueError('march start: %s' % starts)
    s0 = s0s.pop()
    # the 4 samples per step: sampleLevel(row34.x * U, row34.y * V); U a phi of [half-mapped, u_k]
    samples = []
    for k, v in D.items():
        m = re.fullmatch(r'call %%dx\.types\.ResRet\.f32 @dx\.op\.sampleLevel\.f32\(i32 62, %%dx\.types\.Handle %%\d+, %%dx\.types\.Handle %%\d+, float %s, float %s, .*' % (V, V), v)
        if not m:
            continue
        cu, cv = m.groups()
        mu, mv = re.fullmatch(FMUL, D.get(cu, '')), re.fullmatch(FMUL, D.get(cv, ''))
        if not mu or not mv or not D.get(mu.group(2), '').startswith('phi float'):
            continue
        if block_of(line_of(k)) == header or line_of(k) < hl:
            continue
        ph = re.fullmatch(r'phi float \[ %s, %%\d+ \], \[ %s, %s \]' % (V, V, re.escape(header)), D[mu.group(2)])
        if ph:
            samples.append((k, cu, cv, mu.group(2), ph.group(2), mv.group(2)))
    uphi = next(p for p, (_, d, _s) in starts.items() if any(s[4] == p for s in samples))
    vphi = next(p for p in starts if any(s[5] == p for s in samples))
    zphi = next(p for p in starts if p not in (uphi, vphi))
    u0, du, _ = starts[uphi]
    v0, dv, _ = starts[vphi]
    z0, dz, _ = starts[zphi]
    if len(samples) != 4:
        raise ValueError('march samples: %d' % len(samples))
    def flt_of(text):
        return struct.unpack('<d', struct.pack('<Q', int(text, 16)))[0] if text.startswith('0x') else float(text)
    if D[du].startswith('fdiv'):
        # Insane: the step is direction / (steps + 1), steps from the block, and the samples are step * k
        dirx, c1 = du, 1.0
    else:
        unit = op(du, FMULC)
        unit_c = [x for x in unit if not x.startswith('%')]
        dirx = [x for x in unit if x.startswith('%')][0]
        c1 = flt_of(unit_c[0])

    def offset(u):
        if u == uphi:
            return 0
        a, b = op(u, FADD)
        x = b if a == uphi else a
        if x == du:
            return 1
        d, c = op(x, FMULC)
        if d != dirx:
            raise ValueError('sample %s is not along the step' % u)
        return int(round(flt_of(c) / c1))
    ks = []
    for k, cu, cv, ph, uk, vk in samples:
        ks.append((offset(uk), k, cu, cv, ph, uk, vk))
    if sorted(x[0] for x in ks) != [0, 1, 2, 3]:
        raise ValueError('sample offsets %s' % [x[0] for x in ks])
    # the latch's continue test: and(count < 128, inside(next u, v))
    nxt = [k for k, v in D.items() if re.fullmatch(r'and i1 %s, %s' % (V, V), v) and
           re.fullmatch(r'icmp ult i32 %s, \S+' % re.escape(inc[0]), D.get(op(k, r'and i1 %s, %s' % (V, V))[0], ''))]
    if len(nxt) != 1:
        raise ValueError('march continue test: %d' % len(nxt))
    nxt = nxt[0]
    nxu = [k for k, v in D.items() if re.fullmatch(FADD, v) and op(k, FADD)[0] == uphi and block_of(line_of(k)) == block_of(line_of(nxt))]
    nxv = [k for k, v in D.items() if re.fullmatch(FADD, v) and op(k, FADD)[0] == vphi and block_of(line_of(k)) == block_of(line_of(nxt))]
    if len(nxu) != 1 or len(nxv) != 1:
        raise ValueError('march latch position')
    # the hit: index * step + header u, v (block H), then the exit phis
    hit = [k for k, v in D.items() if re.fullmatch(FADD, v) and op(k, FADD)[1] == uphi and
           D.get(op(k, FADD)[0], '').startswith('fmul') and op(op(k, FADD)[0], FMUL)[1] == du]
    if len(hit) != 1:
        raise ValueError('hit position: %d' % len(hit))
    hu = hit[0]
    hidx = op(op(hu, FADD)[0], FMUL)[0]
    hblock = block_of(line_of(hu))
    hv = next(k for k, v in D.items() if re.fullmatch(FADD, v) and op(k, FADD)[1] == vphi and block_of(line_of(k)) == hblock)
    exits = [k for k, v in D.items() if re.fullmatch(r'phi float \[ %s, %s \].*' % (re.escape(hu), re.escape(hblock)), v)]
    exitv = [k for k, v in D.items() if re.fullmatch(r'phi float \[ %s, %s \].*' % (re.escape(hv), re.escape(hblock)), v)]
    if len(exits) != 1 or len(exitv) != 1:
        raise ValueError('hit exit phis')
    eu, ev = exits[0], exitv[0]
    xblock = block_of(line_of(eu))
    xpreds = re.findall(r'\[ [^,]+, (%\d+) \]', D[eu])
    xt = line_of(eu)
    while not lines[xt].startswith('  br '):
        xt += 1
    xm = re.fullmatch(r'  br i1 %s, label (%%\d+), label (%%\d+)' % V, lines[xt])
    if not xm:
        raise ValueError('hit exit branch')
    after_label = xm.group(3)                          # the ray loop's latch: the post-hit code ends there
    q = '%asym.ssx.'
    # Two-phase lazy stereo_cross:
    #   Phase 1 stays the original 4-sample inner loop while all 4 samples are strictly inside this eye's inner border
    #   (zero cb12 matrix loads, zero fdiv, zero extra VGPRs for the ~85-90% of rays that never cross).
    #   Phase 2 (cold path) loads the cb12 eye matrices and continues only for rays that actually cross the inner edge.
    #   Post-hit edge fade (vis = max(fm, fo)) only projects a Phase-1 hit into the other eye when fm < 1.0 (<10% hits).
    ks_sorted = sorted(ks)
    u3_val = ks_sorted[3][5]
    sample_block = block_of(line_of(ks_sorted[0][1]))
    latch_block = block_of(line_of(nxt))
    latch_line = line_of(nxt)
    while not lines[latch_line].startswith('  br '):
        latch_line += 1
    lm = re.fullmatch(r'  br i1 %s, label %s, label (%%\d+)(, !llvm\.loop ![\d]+)?' % (re.escape(nxt), re.escape(header)), lines[latch_line])
    if not lm:
        raise ValueError('march latch branch: %s' % lines[latch_line])
    miss_exit = lm.group(1)
    loop_md = lm.group(2) or ''
    # Phase 1 step-limit operand from `icmp ult i32 <inc>, <limit>` and `<has_steps>` bool from `and i1 <has_steps>, <inb>`
    has_steps_var, _inb_var = op(nxt, r'and i1 %s, %s' % (V, V))
    step_limit = op(has_steps_var, r'icmp ult i32 %s, (%s|\d+)' % (re.escape(inc[0]), V))[0]
    # Phase 1 pm_block entry branch: `br i1 <in_start>, label <pre>, label <xblock>`
    pt = line_of(dz)
    while not lines[pt].startswith('  br '):
        pt += 1
    pm_block = block_of(pt)
    pm = re.fullmatch(r'  br i1 %s, label (%%\d+), label (%%\d+)' % V, lines[pt])
    if not pm or pm.group(2) != pre or pm.group(3) != xblock:
        raise ValueError('march entry branch: %s (expected pre=%s xblock=%s)' % (lines[pt], pre, xblock))
    in_start_var = pm.group(1)

    def load_cross_row(e, name_prefix, cb6_row):
        ld = e.cb(name_prefix + 'l', b6, cb6_row)
        return [e.ex('%s%d' % (name_prefix, j), ld, j) for j in range(4)]

    def emit_other(e, s, u, C0, Cd, ok_var):
        """The other eye's (u, v) at march parameter s, and whether the sample at this eye's u crossed into it."""
        cw = e.mad('w', s, Cd['w'], C0['w'])
        rw = e.f('rw', 'fdiv', '1.000000e+00', cw)
        ub = e.mad('ub', e.f('nx', 'fmul', e.mad('cx', s, Cd['x'], C0['x']), rw), '5.000000e-01', '5.000000e-01')
        vb = e.mad('vb', e.f('ny', 'fmul', e.mad('cy', s, Cd['y'], C0['y']), rw), '-5.000000e-01', '5.000000e-01')
        inner = e('in', 'select i1 %s, i1 %s, i1 %s' % (right, e('lo', 'fcmp fast ole float %s, 0.000000e+00' % u),
                                                        e('hi', 'fcmp fast oge float %s, 1.000000e+00' % u)))
        au = e.un('au', 6, e.f('bu', 'fadd', ub, '-5.000000e-01'))
        av = e.un('av', 6, e.f('bv', 'fadd', vb, '-5.000000e-01'))
        inb = e.both('inb', e('iu', 'fcmp fast olt float %s, 5.000000e-01' % au), e('iv', 'fcmp fast olt float %s, 5.000000e-01' % av))
        valid = e.both('ok', ok_var, e('wp', 'fcmp fast ogt float %s, 0.000000e+00' % cw))
        c = e.both('x', e.both('c', inner, inb), valid)
        return ub, vb, c, valid

    # Snapshot the original sample_block body (post-PHI -> br hit_any) and hblock body BEFORE mutating `lines`.
    sb_start = label_line(sample_block) + 1
    while ' = phi ' in lines[sb_start]:
        sb_start += 1
    sb_end = sb_start
    while not lines[sb_end].startswith('  br '):
        sb_end += 1
    sb_orig_lines = list(lines[sb_start:sb_end + 1])
    sbm = re.fullmatch(r'  br i1 %s, label %s, label %s(.*)' % (V, re.escape(hblock), re.escape(latch_block)), sb_orig_lines[-1])
    if not sbm:
        raise ValueError('sample block branch: %s' % sb_orig_lines[-1])

    hb_start = label_line(hblock) + 1
    hb_end = hb_start
    while not lines[hb_end].startswith('  br '):
        hb_end += 1
    hb_orig_lines = list(lines[hb_start:hb_end])
    if lines[hb_end] != '  br label %s' % xblock:
        raise ValueError('hblock branch: %s' % lines[hb_end])

    # Snapshot post-hit start-UV usage before modifying anything
    want_start = bool(uses(inits[uphi], xt + 1, label_line(after_label)) or uses(inits[vphi], xt + 1, label_line(after_label)))

    # 1. pm_block: lightweight 5-op check; only jump to Phase 2 if first jittered sample already crossed inner border
    p_pm = Emit(q)
    ok_var = p_pm.both('ok', two, p_pm('nf', 'xor i1 %s, true' % fpp))
    st_in = p_pm('st.in', 'select i1 %s, i1 %s, i1 %s' % (
        right,
        p_pm('st.lo', 'fcmp fast ole float %s, 0.000000e+00' % inits[uphi]),
        p_pm('st.hi', 'fcmp fast oge float %s, 1.000000e+00' % inits[uphi]),
    ))
    st_try = p_pm.both('st.try', ok_var, st_in)
    pm_patch = p_pm.lines + [
        '  br i1 %s, label %s, label %sst.chk' % (in_start_var, pre, q),
        '',
        'asym.ssx.st.chk:',
        '  br i1 %s, label %sp2.from_st, label %s' % (st_try, q, xblock),
        '',
        'asym.ssx.p2.from_st:',
        '  %sst.z0 = fmul fast float %s, %s' % (q, dz, s0),
        '  %sst.zi = fadd fast float %sst.z0, %s' % (q, q, z0),
        '  br label %sp2.prep' % q,
    ]

    # 2. Phase 1 header split right after last sample coord (u_3, v_3): exit to Phase 2 iff u_3 crossed inner border
    last_coord = max(max(line_of(x[5]) for x in ks_sorted), max(line_of(x[6]) for x in ks_sorted))
    p_hdr = Emit(q + 'b3.')
    b3_in = p_hdr('in', 'select i1 %s, i1 %s, i1 %s' % (
        right,
        p_hdr('lo', 'fcmp fast ole float %s, 0.000000e+00' % u3_val),
        p_hdr('hi', 'fcmp fast oge float %s, 1.000000e+00' % u3_val),
    ))
    b3_go = p_hdr.both('go', ok_var, b3_in)
    hdr_split = p_hdr.lines + [
        '  br i1 %s, label %sp2.prep, label %sp1.cont' % (b3_go, q, q),
        '',
        'asym.ssx.p1.cont:',
    ]

    # 3. Phase 1 hblock: add 1 FMA for hit depth `p1.hz = fma(hidx, dz, zphi)` (used only if fm < 1.0)
    p1_hz_line = '  %sp1.hz = call float @dx.op.tertiary.f32(i32 46, float %s, float %s, float %s)' % (q, hidx, dz, zphi)

    # 4. Phase 1 latch exit block (outside the Phase 1 loop!): enter Phase 2 iff has_steps && ok && nxu crossed inner
    p_ex = Emit(q + 'nx.')
    nx_in = p_ex('in', 'select i1 %s, i1 %s, i1 %s' % (
        right,
        p_ex('lo', 'fcmp fast ole float %s, 0.000000e+00' % nxu[0]),
        p_ex('hi', 'fcmp fast oge float %s, 1.000000e+00' % nxu[0]),
    ))
    nx_go = p_ex.both('go', p_ex.both('c1', has_steps_var, nx_in), ok_var)
    p1_exit_block = [
        '',
        'asym.ssx.p1.exit:',
    ] + p_ex.lines + [
        '  br i1 %s, label %sp2.prep, label %s' % (nx_go, q, miss_exit),
    ]

    # 5. Cold Phase 2 blocks (inserted right before xblock): prep -> hdr -> hit / latch -> miss
    p2_prep = Emit(q + 'p2.')
    p2_cnt0 = '%sp2.cnt0' % q
    p2_u0   = '%sp2.u0' % q
    p2_v0   = '%sp2.v0' % q
    p2_z0   = '%sp2.z0' % q
    p2_chk  = '%sp2.nchk' % q
    z_latch_m = re.search(r'\[ (%[\w.]+), ' + re.escape(latch_block) + r' \]', D[zphi])
    if not z_latch_m:
        raise ValueError('zphi latch incoming: %s' % D[zphi])
    p2_prep.lines += [
        '  %s = phi i32 [ 0, %sp2.from_st ], [ %s, %s ], [ %s, %sp1.exit ]' % (p2_cnt0, q, counter, header, inc[0], q),
        '  %s = phi float [ %s, %sp2.from_st ], [ %s, %s ], [ %s, %sp1.exit ]' % (p2_u0, inits[uphi], q, uphi, header, nxu[0], q),
        '  %s = phi float [ %s, %sp2.from_st ], [ %s, %s ], [ %s, %sp1.exit ]' % (p2_v0, inits[vphi], q, vphi, header, nxv[0], q),
        '  %s = phi float [ %sst.zi, %sp2.from_st ], [ %s, %s ], [ %s, %sp1.exit ]' % (p2_z0, q, q, zphi, header, z_latch_m.group(1), q),
        '  %s = phi i1 [ true, %sp2.from_st ], [ false, %s ], [ true, %sp1.exit ]' % (p2_chk, q, header, q),
    ]
    C0_2, Cd_2 = {}, {}
    for cb6_row, n in ((45, 'x'), (46, 'y'), (47, 'w')):
        mr = load_cross_row(p2_prep, 'm' + n, cb6_row)
        t0 = p2_prep.mad('c0%sa' % n, u0, mr[0], mr[3])
        t0 = p2_prep.mad('c0%sb' % n, v0, mr[1], t0)
        C0_2[n] = p2_prep.mad('c0%s' % n, z0, mr[2], t0)
        td = p2_prep.f('cd%sa' % n, 'fmul', du, mr[0])
        td = p2_prep.mad('cd%sb' % n, dv, mr[1], td)
        Cd_2[n] = p2_prep.mad('cd%s' % n, dz, mr[2], td)
    left2 = p2_prep.sel('left', right, '0.000000e+00', '1.000000e+00')
    this_off2 = p2_prep.sel('toff', right, '1.000000e+00', '0.000000e+00')
    # When need_chk is true (came from from_st or p1.exit), verify the entry sample actually lands inside the other eye
    p2_chk_s = p2_prep.f('chks', 'fadd', s0, p2_prep('chkf', 'uitofp i32 %s to float' % p2_cnt0))
    p2_ce = Emit(q + 'p2.chk.')
    _, _, p2_chk_c, _ = emit_other(p2_ce, p2_chk_s, p2_u0, C0_2, Cd_2, ok_var)
    p2_prep.lines += p2_ce.lines
    p2_enter = p2_prep('enter', 'select i1 %s, i1 %s, i1 true' % (p2_chk, p2_chk_c))
    p2_prep.lines.append('  br i1 %s, label %sp2.hdr, label %s' % (p2_enter, q, xblock))

    # Phase 2 loop header (evaluates 4 samples with other-eye crossing + cloned depth test)
    p2_hdr = Emit(q + 'p2.m.')
    p2_cnt = '%sp2.cnt' % q
    p2_u   = '%sp2.u' % q
    p2_v   = '%sp2.v' % q
    p2_z   = '%sp2.z' % q
    p2_hdr.lines += [
        '  %s = phi i32 [ %s, %sp2.prep ], [ %sp2.inc, %sp2.latch ]' % (p2_cnt, p2_cnt0, q, q, q),
        '  %s = phi float [ %s, %sp2.prep ], [ %sp2.nxu, %sp2.latch ]' % (p2_u, p2_u0, q, q, q),
        '  %s = phi float [ %s, %sp2.prep ], [ %sp2.nxv, %sp2.latch ]' % (p2_v, p2_v0, q, q, q),
        '  %s = phi float [ %s, %sp2.prep ], [ %sp2.nxz, %sp2.latch ]' % (p2_z, p2_z0, q, q, q),
    ]
    p2_base = p2_hdr.f('s', 'fadd', s0, p2_hdr('cf', 'uitofp i32 %s to float' % p2_cnt))
    p2_uk = [p2_u]
    p2_vk = [p2_v]
    for k in (1, 2, 3):
        if k == 1:
            p2_uk.append(p2_hdr.f('u1', 'fadd', p2_u, du))
            p2_vk.append(p2_hdr.f('v1', 'fadd', p2_v, dv))
        else:
            kf = '%d.000000e+00' % k
            p2_uk.append(p2_hdr.mad('u%d' % k, du, kf, p2_u))
            p2_vk.append(p2_hdr.mad('v%d' % k, dv, kf, p2_v))
    p2_U, p2_V = [], []
    for k in range(4):
        gk = Emit(q + 'p2.m%d.' % k)
        sk = gk.f('s', 'fadd', p2_base, '%d.000000e+00' % k) if k else p2_base
        ub, vb, ck, _ = emit_other(gk, sk, p2_uk[k], C0_2, Cd_2, ok_var)
        other_sbs = gk.f('h', 'fmul', gk.f('o', 'fadd', ub, left2), '5.000000e-01')
        this_sbs  = gk.f('th', 'fmul', gk.f('to', 'fadd', p2_uk[k], this_off2), '5.000000e-01')
        p2_U.append(gk.sel('U', ck, other_sbs, this_sbs))
        p2_V.append(gk.sel('V', ck, vb, p2_vk[k]))
        p2_hdr.lines += gk.lines

    # Clone sample_block body (post-PHI -> br hit_any) with SSA renaming
    sb_defs = set()
    for l in sb_orig_lines[:-1]:
        mdef = re.match(r'  (%[\w.]+) = ', l)
        if mdef:
            sb_defs.add(mdef.group(1))
    sb_sub_map = {zphi: p2_z}
    for k, (_off, _smp, _cu, _cv, ph_u, _uk, vk_orig) in enumerate(ks_sorted):
        sb_sub_map[ph_u] = p2_U[k]
        sb_sub_map[vk_orig] = p2_V[k]
    for dvar in sb_defs:
        sb_sub_map[dvar] = q + 'p2.s.' + dvar.lstrip('%')

    def apply_map(text, mp):
        return re.sub(r'%[\w.]+', lambda m: mp.get(m.group(0), m.group(0)), text)

    for l in sb_orig_lines[:-1]:
        p2_hdr.lines.append(apply_map(l, sb_sub_map))
    p2_hit_any = apply_map(sbm.group(1), sb_sub_map)
    p2_hdr.lines.append('  br i1 %s, label %sp2.hit, label %sp2.latch%s' % (p2_hit_any, q, q, sbm.group(2)))

    # Clone hblock into asym.ssx.p2.hit + compute other-eye hit (hc, hv, hub, hvb) and start UV if needed
    hb_defs = set()
    for l in hb_orig_lines:
        mdef = re.match(r'  (%[\w.]+) = ', l)
        if mdef:
            hb_defs.add(mdef.group(1))
    hb_sub_map = dict(sb_sub_map)
    hb_sub_map[uphi] = p2_u
    hb_sub_map[vphi] = p2_v
    for dvar in hb_defs:
        hb_sub_map[dvar] = q + 'p2.h.' + dvar.lstrip('%')
    p2_hit_lines = ['  ' + apply_map(l[2:], hb_sub_map) for l in hb_orig_lines]
    p2_hidx = hb_sub_map[hidx]
    p2_hu_self = hb_sub_map[hu]
    p2_hv_self = hb_sub_map[hv]
    p2_he = Emit(q + 'p2.hx.')
    p2_hs = p2_he.f('s', 'fadd', p2_base, p2_hidx)
    p2_hub, p2_hvb, p2_hc, p2_hval = emit_other(p2_he, p2_hs, p2_hu_self, C0_2, Cd_2, ok_var)
    if want_start:
        p2_se = Emit(q + 'p2.st.')
        p2_sub, p2_svb, _, _ = emit_other(p2_se, s0, inits[uphi], C0_2, Cd_2, ok_var)
        p2_he.lines += p2_se.lines
    p2_hit_lines += p2_he.lines + ['  br label %s' % xblock]

    # Phase 2 latch
    p2_le = Emit(q + 'p2.')
    p2_le.lines += [
        '  %sp2.du4 = fmul fast float %s, %s.000000e+00' % (q, du, per),
        '  %sp2.dv4 = fmul fast float %s, %s.000000e+00' % (q, dv, per),
        '  %sp2.dz4 = fmul fast float %s, %s.000000e+00' % (q, dz, per),
        '  %sp2.nxu = fadd fast float %s, %sp2.du4' % (q, p2_u, q),
        '  %sp2.nxv = fadd fast float %s, %sp2.dv4' % (q, p2_v, q),
        '  %sp2.nxz = fadd fast float %s, %sp2.dz4' % (q, p2_z, q),
        '  %sp2.inc = add i32 %s, %s' % (q, p2_cnt, per),
        '  %sp2.has = icmp ult i32 %sp2.inc, %s' % (q, q, step_limit),
    ]
    p2_nu = p2_le.un('nu', 6, p2_le.f('du0', 'fadd', '%sp2.nxu' % q, '-5.000000e-01'))
    p2_nv = p2_le.un('nv', 6, p2_le.f('dv0', 'fadd', '%sp2.nxv' % q, '-5.000000e-01'))
    p2_in_self = p2_le.both('inself', p2_le('iu', 'fcmp fast olt float %s, 5.000000e-01' % p2_nu),
                            p2_le('iv', 'fcmp fast olt float %s, 5.000000e-01' % p2_nv))
    p2_ne = Emit(q + 'p2.n.')
    p2_ns = p2_ne.f('s', 'fadd', p2_base, '%d.000000e+00' % int(per))
    _, _, p2_cn, _ = emit_other(p2_ne, p2_ns, '%sp2.nxu' % q, C0_2, Cd_2, ok_var)
    p2_le.lines += p2_ne.lines
    p2_go = p2_le.both('cont', '%sp2.has' % q, p2_le('any', 'or i1 %s, %s' % (p2_in_self, p2_cn)))
    p2_le.lines += [
        '  br i1 %s, label %sp2.hdr, label %sp2.miss%s' % (p2_go, q, q, loop_md),
        '',
        'asym.ssx.p2.miss:',
        '  br label %s' % xblock,
    ]

    p2_blocks = (
        ['', 'asym.ssx.p2.prep:'] + p2_prep.lines +
        ['', 'asym.ssx.p2.hdr:'] + p2_hdr.lines +
        ['', 'asym.ssx.p2.hit:'] + p2_hit_lines +
        ['', 'asym.ssx.p2.latch:'] + p2_le.lines
    )

    # Apply edits to `lines` from bottom to top so earlier line indices stay valid!
    # A. xblock existing PHIs: rename pm_block -> asym.ssx.st.chk and append p2.hit / p2.prep / p2.miss
    xl = label_line(xblock) + 1
    xphi_end = xl
    while ' = phi ' in lines[xphi_end]:
        xphi_end += 1
    hit_phi_var = xm.group(1)
    for i in range(xl, xphi_end):
        l = lines[i].replace(', %s ]' % pm_block, ', %sst.chk ]' % q)
        var = re.match(r'  (%[\w.]+) = phi ', l).group(1)
        m_miss = re.search(r'\[ ([^,]+), %s \]' % re.escape(miss_exit), l)
        miss_val = m_miss.group(1)
        if var == hit_phi_var:
            p2_val = 'true'
        elif var == eu:
            p2_val = p2_hu_self
        elif var == ev:
            p2_val = p2_hv_self
        else:
            raise ValueError('unexpected xblock phi %s: %s' % (var, l))
        lines[i] = l + ', [ %s, %sp2.hit ], [ %s, %sp2.prep ], [ %s, %sp2.miss ]' % (p2_val, q, miss_val, q, miss_val, q)

    all_xpreds = [('%sst.chk' % q if pr == pm_block else pr) for pr in xpreds] + ['%sp2.hit' % q, '%sp2.prep' % q, '%sp2.miss' % q]
    X = q + 'x.'
    new_xphis = []
    phi_specs = [
        ('p2hit', 'i1',    {'%sp2.hit' % q: 'true'}, 'false'),
        ('hc',    'i1',    {'%sp2.hit' % q: p2_hc},  'false'),
        ('hv',    'i1',    {'%sp2.hit' % q: p2_hval}, 'false'),
        ('hu',    'float', {'%sp2.hit' % q: p2_hub}, '0.000000e+00'),
        ('hb',    'float', {'%sp2.hit' % q: p2_hvb}, '0.000000e+00'),
        ('hz',    'float', {hblock: '%sp1.hz' % q},  '0.000000e+00'),
    ]
    if want_start:
        phi_specs += [
            ('su', 'float', {'%sp2.hit' % q: p2_sub}, inits[uphi]),
            ('sv', 'float', {'%sp2.hit' % q: p2_svb}, inits[vphi]),
        ]
    for name, ty, ov_map, default_v in phi_specs:
        inc_ = ', '.join('[ %s, %s ]' % (ov_map.get(pr, default_v), pr) for pr in all_xpreds)
        new_xphis.append('  %s%s = phi %s %s' % (X, name, ty, inc_))

    # Insert select effu/effv (and effsu/effsv) before xblock's branch, and insert new_xphis at xl
    pe = Emit(X)
    effu = pe.sel('u', X + 'hc', X + 'hu', eu)
    effv = pe.sel('v', X + 'hc', X + 'hb', ev)
    if want_start:
        effsu = pe.sel('esu', X + 'hc', X + 'su', inits[uphi])
        effsv = pe.sel('esv', X + 'hc', X + 'sv', inits[vphi])
    lines[xt:xt] = pe.lines
    lines[xl:xl] = new_xphis
    # Insert Cold Phase 2 blocks right before xblock label
    xblock_lbl_i = label_line(xblock)
    lines[xblock_lbl_i:xblock_lbl_i] = p2_blocks
    # B. Phase 1 latch branch -> asym.ssx.p1.exit + append p1_exit_block right after latch
    lines[latch_line] = '  br i1 %s, label %s, label %sp1.exit%s' % (nxt, header, q, loop_md)
    lines[latch_line + 1:latch_line + 1] = p1_exit_block
    # C. Phase 1 hblock: insert p1.hz right before `br label <xblock>`
    lines[hb_end:hb_end] = [p1_hz_line]
    # D. Update PHIs between `last_coord` and `latch_line` that came from `header` -> `%asym.ssx.p1.cont`
    for i in range(last_coord + 1, latch_line):
        if ' = phi ' in lines[i]:
            lines[i] = lines[i].replace(', %s ]' % header, ', %sp1.cont ]' % q)
    # E. Split Phase 1 header right after `last_coord`
    lines[last_coord + 1:last_coord + 1] = hdr_split
    # F. Replace pm_block entry branch with lightweight check
    lines[pt:pt + 1] = pm_patch

    # Recompute post-hit range [lo, hi)
    xt_new = label_line(xblock) + 1
    while not lines[xt_new].startswith('  br '):
        xt_new += 1
    lo = xt_new + 1
    hi = label_line(after_label)
    rewrites = [(eu, effu), (ev, effv)] + ([(inits[uphi], effsu), (inits[vphi], effsv)] if want_start else [])
    for old, new in rewrites:
        for i in uses(old, lo, hi):
            sub(i, old, new)
    # the post-hit eye half: the crossed hit's motion, colour and material are read in the other eye's half
    is_classifier = 'gRayInfluences' in ir
    D = dict(re.findall(r'(?m)^  (%[\w.]+) = (.*)$', '\n'.join(lines)))
    flips = 0
    for k, v in list(D.items()):
        m = re.fullmatch(r'icmp eq i32 %s, 2' % V, v)
        if not m or not any(m.group(1) in extract(r, 3) for r in cbrow(b6, 40, 'i32')):
            continue
        i = line_of(k)
        if not lo <= i < hi:
            continue
        nn = '%sf%d' % (X, flips)
        for j in uses(k, i + 1, hi):
            sub(j, k, nn)
        lines[i + 1:i + 1] = ['  %s = xor i1 %s, %shc' % (nn, k, X)]
        hi += 1
        flips += 1
    expected_flips = 0 if is_classifier else 2
    if flips != expected_flips:
        raise ValueError('post-hit eye halves: %d (expected %d)' % (flips, expected_flips))
    # 2.51's post-hit scene-colour half-frame UV clamp uses b6[40].w arithmetically ((k - 1)*0.5 + eps .. k*0.5 - eps)
    D = dict(re.findall(r'(?m)^  (%[\w.]+) = (.*)$', '\n'.join(lines)))
    clamps = 0
    for r in cbrow(b6, 40, 'i32'):
        for e in extract(r, 3):
            cuses = [j for j in uses(e, lo, hi) if re.fullmatch(r'  %s = add i32 %s, -1' % (V, re.escape(e)), lines[j])]
            if not cuses:
                continue
            ei = line_of(e)
            if not lo <= ei < hi:
                raise ValueError('post-hit clamp eye load %s outside [%d, %d)' % (e, lo, hi))
            knz, kdo, kflp, kn = '%sknz%d' % (X, clamps), '%skdo%d' % (X, clamps), '%skflp%d' % (X, clamps), '%sk%d' % (X, clamps)
            for j in uses(e, ei + 1, hi):
                sub(j, e, kn)
            patch = [
                '  %s = icmp ne i32 %s, 0' % (knz, e),
                '  %s = and i1 %shc, %s' % (kdo, X, knz),
                '  %s = sub i32 3, %s' % (kflp, e),
                '  %s = select i1 %s, i32 %s, i32 %s' % (kn, kdo, kflp, e),
            ]
            lines[ei + 1:ei + 1] = patch
            hi += len(patch)
            clamps += 1
    expected_clamps = 0 if is_classifier else 1
    if clamps != expected_clamps:
        raise ValueError('post-hit clamp eye halves: %d (expected %d)' % (clamps, expected_clamps))
    # Lazy post-hit edge fade: vis = max(fm, fo)
    #   - If p2hit: reuse (hc, hv, hu, hb) already computed in Phase 2.
    #   - Else if fm < 1.0 && ok: project the single Phase-1 hit point (eu, ev, hz) into the other eye.
    #   - Else (~85% of all hits!): fm == 1.0 (or !ok), so vis = fm with ZERO cb12 loads and ZERO fdiv!
    D = dict(re.findall(r'(?m)^  (%[\w.]+) = (.*)$', '\n'.join(lines)))
    scale, bias = ('1.000000e+02', '5.000000e+01') if is_classifier else ('2.000000e+01', '1.000000e+01')

    def chain(val):
        a = next(k for k, v in D.items() if v == 'fadd fast float %s, -5.000000e-01' % val and lo <= line_of(k) < hi)
        b = next(k for k, v in D.items() if re.fullmatch(r'call float @dx\.op\.unary\.f32\(i32 6, float %s\).*' % re.escape(a), v))
        c = next(k for k, v in D.items() if v == 'fmul fast float %s, %s' % (b, scale))
        d = next(k for k, v in D.items() if v == 'fsub fast float %s, %s' % (bias, c))
        return next(k for k, v in D.items() if re.fullmatch(r'call float @dx\.op\.unary\.f32\(i32 7, float %s\).*' % re.escape(d), v))

    fu, fv = chain(effu), chain(effv)
    fm = [k for k, v in D.items() if re.fullmatch(r'call float @dx\.op\.binary\.f32\(i32 36, float %s, float %s\).*' % (re.escape(fu), re.escape(fv)), v)]
    if len(fm) != 1:
        raise ValueError('hit edge fade')
    fm = fm[0]
    fl = line_of(fm)
    fblock = block_of(fl)
    use = uses(fm, fl + 1, hi)
    if len(use) != 1:
        raise ValueError('hit edge fade used %d times' % len(use))

    # Branch 1: p2hit -> reuse X.hc / X.hv / X.hu / X.hb
    fe2 = Emit(X + 'e2.')
    fades2 = []
    for ax, (a, b) in enumerate(((eu, X + 'hu'), (ev, X + 'hb'))):
        o = fe2.sel('o%d' % ax, X + 'hc', a, b)
        t = fe2.un('a%d' % ax, 6, fe2.f('d%d' % ax, 'fadd', o, '-5.000000e-01'))
        fades2.append(fe2.un('s%d' % ax, 7, fe2.f('f%d' % ax, 'fsub', bias, fe2.f('m%d' % ax, 'fmul', t, scale))))
    fo2 = fe2.sel('ov', X + 'hv', fe2.bin('om', 36, fades2[0], fades2[1]), '0.000000e+00')
    vis2 = fe2.bin('vis', 35, fm, fo2)

    # Branch 2: !p2hit && fu < 1.0 && inner_half && ok -> project single hit point (eu, ev, X.hz) to other eye via cb6[45..47]
    fe1 = Emit(X + 'e1.')
    ch = {}
    for cb6_row, n in ((45, 'x'), (46, 'y'), (47, 'w')):
        mr = load_cross_row(fe1, 'm' + n, cb6_row)
        t = fe1.mad('c%sa' % n, eu, mr[0], mr[3])
        t = fe1.mad('c%sb' % n, ev, mr[1], t)
        ch[n] = fe1.mad('c%s' % n, X + 'hz', mr[2], t)
    chx, chy, chw = ch['x'], ch['y'], ch['w']
    rw1 = fe1.f('rw', 'fdiv', '1.000000e+00', chw)
    ub1 = fe1.mad('ub', fe1.f('nx', 'fmul', chx, rw1), '5.000000e-01', '5.000000e-01')
    vb1 = fe1.mad('vb', fe1.f('ny', 'fmul', chy, rw1), '-5.000000e-01', '5.000000e-01')
    wp1 = fe1('wp', 'fcmp fast ogt float %s, 0.000000e+00' % chw)
    fades1 = []
    for ax, cval in enumerate((ub1, vb1)):
        t = fe1.un('a%d' % ax, 6, fe1.f('d%d' % ax, 'fadd', cval, '-5.000000e-01'))
        fades1.append(fe1.un('s%d' % ax, 7, fe1.f('f%d' % ax, 'fsub', bias, fe1.f('m%d' % ax, 'fmul', t, scale))))
    fo1 = fe1.sel('ov', wp1, fe1.bin('om', 36, fades1[0], fades1[1]), '0.000000e+00')
    vis1 = fe1.bin('vis', 35, fm, fo1)

    vis_final = X + 'e.vis'
    # Only the inner horizontal fade strip (fu < 1.0 && inner_half) can ever have fo > fm:
    # vertical FOV matches between eyes (fv_other == fv), and outer-edge hits shift further off-screen in the other eye.
    ef_blocks = [
        '  %sef.fult = fcmp fast olt float %s, 1.000000e+00' % (q, fu),
        '  %sef.lt5 = fcmp fast olt float %s, 5.000000e-01' % (q, eu),
        '  %sef.gt5 = fcmp fast ogt float %s, 5.000000e-01' % (q, eu),
        '  %sef.in = select i1 %s, i1 %sef.lt5, i1 %sef.gt5' % (q, right, q, q),
        '  %sef.c0 = and i1 %sef.fult, %sef.in' % (q, q, q),
        '  %sef.need1 = and i1 %sef.c0, %s' % (q, q, ok_var),
        '  br i1 %sp2hit, label %sef.p2, label %sef.chk1' % (X, q, q),
        '',
        'asym.ssx.ef.p2:',
    ] + fe2.lines + [
        '  br label %sef.done' % q,
        '',
        'asym.ssx.ef.chk1:',
        '  br i1 %sef.need1, label %sef.p1, label %sef.done' % (q, q, q),
        '',
        'asym.ssx.ef.p1:',
    ] + fe1.lines + [
        '  br label %sef.done' % q,
        '',
        'asym.ssx.ef.done:',
        '  %s = phi float [ %s, %sef.p2 ], [ %s, %sef.p1 ], [ %s, %sef.chk1 ]' % (vis_final, vis2, q, vis1, q, fm, q),
    ]
    sub(use[0], fm, vis_final)
    lines[fl + 1:fl + 1] = ef_blocks
    # Update any PHI in after_label whose predecessor was fblock -> %asym.ssx.ef.done
    al = label_line(after_label) + 1
    while al < len(lines) and ' = phi ' in lines[al]:
        lines[al] = lines[al].replace(', %s ]' % fblock, ', %sef.done ]' % q)
        al += 1

    # Grow cb6 metadata to 768 bytes (3x256B page) for CPU-precomputed cross-eye 3x4 matrix M in cb6[45..47].
    return grow_b6_to(add_declarations('\n'.join(lines)), 768), 1


def build(original, key=None, merge=True):
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        ir = ham.disassemble(original, work)
        count = fades = merges = halves = 0
        if key == FILL:
            ir, merges = fill_merge(ir)
        else:
            ir, count = shift_reconstruction(ir)
            if key in TRACES:
                if merge:
                    ir, merges = wide_merge(ir)
                ir, crossed = stereo_cross(ir)
                fades += crossed
            elif key == PLANAR:
                if merge:
                    ir, merges = planar_merge(ir)
                ir, halves = eye_half_exit(ir)
            else:
                ir, crossed = stereo_cross(ir)
                if crossed:
                    fades += crossed
                else:
                    ir, fades = shared_view_fade(ir)
        container = ham.assemble(ir, work)
    if dc.dxil_hash(container) != container[4:20]:
        raise RuntimeError('validator output hash mismatch')
    return container, count, fades, merges, halves


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--shaders', type=Path, required=True, help='original shaders named <fnv1a>.dxil')
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--es-out', type=Path, help='also write the traces without the wide merge (engine stereo)')
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    failed = 0
    for key, name in SHADERS.items():
        source = args.shaders / ('%016x.dxil' % key)
        if not source.exists():
            print('MISSING %016x %s' % (key, name)); failed += 1; continue
        original = source.read_bytes()
        if ham.fnv1a(original) != key:
            raise RuntimeError('%s does not hash to its name' % source)
        try:
            patched, count, fades, merges, halves = build(original, key)
        except Exception as error:
            print('FAILED %016x %s: %s' % (key, name, error)); failed += 1; continue
        (args.out / ('%016x.dxil' % key)).write_bytes(patched)
        print('OK %016x %s: %d reconstruction site(s) shifted, %d shared-view fade(s), %d wide merge(s), '
              '%d eye-half exit(s), %d -> %d bytes'
              % (key, name, count, fades, merges, halves, len(original), len(patched)))
        if args.es_out and (key in TRACES or key == PLANAR):
            args.es_out.mkdir(parents=True, exist_ok=True)
            try:
                clean = build(original, key, merge=False)[0]
            except Exception as error:
                print('FAILED %016x %s (engine stereo): %s' % (key, name, error)); failed += 1; continue
            (args.es_out / ('%016x.dxil' % key)).write_bytes(clean)
            print('OK %016x engine stereo, no wide merge: %d bytes' % (key, len(clean)))
    return 1 if failed else 0


if __name__ == '__main__':
    sys.exit(main())
