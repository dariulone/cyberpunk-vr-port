"""2.5 engine stereo: the tiled light pass lights both eyes in ONE dispatch (2026-11-05, shared lighting).

The engine dispatches every tiled-light permutation once per eye (RenderLightBuffers), and each dispatch walks the
tile list of the whole side-by-side frame: a group of the other eye's half loads its tile and depth and leaves
(b1 row 53.x, the dispatch's eye, against the pixel's half -- leftWidth = b0 row 2.x / 2). Apart from that test the
shader reads nothing of the eye's camera block: b1 row 53 is its only b1 read, the eyes' pixel->world inverses are
both in b12 (rows 77-80 left, 97-100 right; the first-person ones beside them), picked by that same eye value.

The twin (an ALTERNATE of the stereo_merge twin, Render/HiddenAreaShaders.cpp group 16, CyberpunkVR_StereoLightMergePatch):

  * every use of b1 row 53.x becomes the pixel's own eye (1 left of leftWidth, 2 right of it; 0 stays 0, the mono
    frame), so the left eye's dispatch lights every tile with its own eye's matrices and none leaves early;
  * the right eye's dispatch (b1 row 53.x == 2) returns right after the group barrier: its tiles were lit;
  * the view origin (stereo_merge's eye_view: the eye's position instead of the engine's stereo centre in b12 row 0)
    is the pixel's eye position from that eye's inverse: its depth column (b12 row 79 / 99) over its w -- the point
    every ray of the eye starts from. In the mono frame the engine's row 0 stays.

A permutation that reads any other b1 row, or lacks the b12 layout, is not built (it keeps its stereo_merge twin).

  py -3.13 -B stereo_light_merge_shaders.py --shaders DIR_WITH_ORIGINAL_DXIL --out OUT_DIR
"""
import argparse
import re
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'hidden_area_tests'))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import ham_shaders as ham
import dxil_container as dc
import stereo_ssr_merge_shaders as sm

EYE_ROW = 53
EYE_LANE = 1
INVERSE_ROWS = {1: (81, 82, 83, 84), 2: (101, 102, 103, 104)}   # b12 pixel->world (2.51, +4 from 2.5), by eye: x, y, depth, constant
DEPTH_COLUMN = {1: 83, 2: 103}
LEFT_WIDTH = '@"\\01?leftWidth@@3HA"'
F, I = sm.F, sm.I


def cb_load(kind, handle, row):
    return (r'(?m)^  (%[\w.]+) = call ' + re.escape(kind) + r' @dx\.op\.cbufferLoadLegacy\.' +
            ('f32' if kind == F else 'i32') + r'\(i32 59, %dx\.types\.Handle ' + re.escape(handle) + r', i32 ' +
            str(row) + r'\)')


def check(ir, b1, b12):
    rows = set(re.findall(r'@dx\.op\.cbufferLoadLegacy\.(?:f32|i32)\(i32 59, %dx\.types\.Handle ' + re.escape(b1) +
                          r', i32 (\d+)\)', ir))
    if rows != {str(EYE_ROW)}:
        raise ValueError('b1 rows read: %s (only %d is per dispatch-safe)' % (sorted(rows), EYE_ROW))
    for eye, rows in INVERSE_ROWS.items():
        for row in rows:
            if not re.search(cb_load(F, b12, row), ir):
                raise ValueError('b12 row %d (eye %d inverse) is not read' % (row, eye))
    if LEFT_WIDTH not in ir:
        raise ValueError('no group-shared leftWidth')


def pixel_x(ir):
    """The pixel column compared with the group-shared left width (the half test)."""
    loads = re.findall(r'(?m)^  (%\d+) = load i32, i32 addrspace\(3\)\* ' + re.escape(LEFT_WIDTH), ir)
    xs = set()
    for value in loads:
        xs.update(re.findall(r'(?m)^  %\d+ = icmp ult i32 (%\d+), ' + re.escape(value) + r'$', ir))
    if len(xs) != 1:
        raise ValueError('pixel half test: %d candidates' % len(xs))
    return xs.pop()


def return_block(ir):
    """The block that is only `ret void` -- where the eye's early-outs go."""
    found = re.findall(r'(?m)^; <label>:(\d+) .*\n  ret void$', ir)
    if len(found) != 1:
        raise ValueError('return block: %d candidates' % len(found))
    return found[0]


def pixel_eye(tag, x):
    """Lines that make %<tag>.e: 0 when the dispatch's eye (%lm.dv) is 0 (mono), else the pixel's own eye."""
    return ['  %%%s.w = load i32, i32 addrspace(3)* %s, align 4' % (tag, LEFT_WIDTH),
            '  %%%s.l = icmp ult i32 %s, %%%s.w' % (tag, x, tag),
            '  %%%s.p = select i1 %%%s.l, i32 1, i32 2' % (tag, tag),
            '  %%%s.z = icmp eq i32 %%lm.dv, 0' % tag,
            '  %%%s.e = select i1 %%%s.z, i32 0, i32 %%%s.p' % (tag, tag, tag)]


def eye_of_pixel(ir, b1, x):
    """Every b1 row 53.x extract becomes the pixel's eye (%lm0.e, computed once in lm.go and reused everywhere)."""
    loads = [v for v in re.findall(cb_load(I, b1, EYE_ROW), ir) if re.fullmatch(r'%\d+', v)]
    if len(loads) < 2:
        raise ValueError('b1 row %d is read %d times (expected the early-out and the inverse choice)' % (EYE_ROW, len(loads)))
    for k, load in enumerate(loads):
        value = sm.extract(ir, load, EYE_LANE, I)
        line = re.search(r'(?m)^  ' + re.escape(value) + r' = extractvalue .*$', ir)
        if ir.index(x + ' = ') > line.start():
            raise ValueError('the pixel column is defined after the eye is read')
        head, tail = ir[:line.end()], ir[line.end():]
        tail, n = re.subn(re.escape(value) + r'\b', '%lm0.e', tail)
        if not n:
            raise ValueError('eye value %s has no uses' % value)
        if k == 0:
            ir = head + '\n' + '\n'.join(pixel_eye('lm0', x)) + tail
        else:
            ir = head + tail
    return ir


def right_dispatch_returns(ir, b1, ret):
    """Exit the right eye's dispatch (b1 row 53.y == 2) BEFORE thread-0 exposure load, LDS writes and barrier(80).
    Also keeps `lm.go:` right after the barrier for downstream foveation and HAM2 patches."""
    m_flat = re.search(
        r'(?m)^  (%\d+) = call i32 @dx\.op\.flattenedThreadIdInGroup\.i32\(i32 96\)[^\n]*\n'
        r'  (%\d+) = icmp eq i32 \1, 0\n'
        r'  br i1 \2, label %(\d+), label %(\d+)\n',
        ir,
    )
    if not m_flat:
        raise ValueError('no flattenedThreadIdInGroup tid==0 branch')
    tid0_lbl, bar_lbl = m_flat.group(3), m_flat.group(4)
    # 1. Insert the dispatch-uniform right-eye exit right before flattenedThreadIdInGroup (after all createHandle calls).
    entry_insert = '\n'.join([
        '  %%lm.d = call %s @dx.op.cbufferLoadLegacy.i32(i32 59, %%dx.types.Handle %s, i32 %d)' % (I, b1, EYE_ROW),
        '  %%lm.dv = extractvalue %s %%lm.d, %d' % (I, EYE_LANE),
        '  %lm.right = icmp eq i32 %lm.dv, 2',
        '  br i1 %%lm.right, label %%%s, label %%lm.entry' % ret,
        '',
        'lm.entry:                                         ; preds = %0',
    ]) + '\n'
    ir = ir[:m_flat.start()] + entry_insert + ir[m_flat.start():]
    # 2. Split right after the group barrier into `lm.go:` (zero-cost fallthrough; keeps anchor for fov/HAM2).
    barrier = re.search(r'(?m)^  call void @dx\.op\.barrier\(i32 80, i32 \d+\).*$', ir)
    if not barrier:
        raise ValueError('no group barrier')
    head, tail = ir[:barrier.end()], ir[barrier.end():]
    tail = re.sub(r', %' + bar_lbl + r' \]', ', %lm.go ]', tail)
    go_insert = [
        '  br label %lm.go',
        '',
        'lm.go:                                            ; preds = %' + bar_lbl,
    ]
    return head + '\n' + '\n'.join(go_insert) + tail, tid0_lbl, bar_lbl


def eye_origin(ir, b0, b12, tid0_lbl, bar_lbl):
    """Precompute left/right world-space eye origin ONCE in thread 0 into LDS before the existing barrier,
    then select per-pixel from LDS using %lm0.l (zero per-pixel fdiv / CBV loads)."""
    load = re.search(cb_load(F, b12, 0), ir)
    if not load:
        raise ValueError('b12 row 0 is not read')
    origin = [sm.extract(ir, load.group(1), c, F) for c in range(3)]
    for value in origin:
        if not re.search(r'(?m)^  %\d+ = fsub fast float ' + re.escape(value) + r', %\d+$', ir):
            raise ValueError('b12 row 0 is not used as an origin (%s)' % value)
    last = re.search(r'(?m)^  ' + re.escape(origin[2]) + r' = .*$', ir)
    if ir.index('%lm0.l = ') > last.start():
        raise ValueError('%lm0.l is defined after the origin')

    # 1. Declare 6 scalar LDS floats (24 B) right beside leftWidth.
    lw_decl = re.search(r'(?m)^' + re.escape(LEFT_WIDTH) + r' = external addrspace\(3\) global i32, align 4$', ir)
    if not lw_decl:
        raise ValueError('no leftWidth LDS declaration')
    lds_decls = '\n'.join(
        '@cvr.%s%d = internal addrspace(3) global float undef, align 4' % (side, c)
        for side in ('el', 'er') for c in range(3)
    )
    ir = ir[:lw_decl.end()] + '\n' + lds_decls + ir[lw_decl.end():]

    # 2. Compute left & right origins once in thread 0, right before `br label %<bar_lbl>` (covered by existing barrier).
    tid0_end = re.search(
        rf'(?m)^  br label %{bar_lbl}\n\n; <label>:{bar_lbl}[^\n]*\n  call void @dx\.op\.barrier\(i32 80, i32 \d+\)',
        ir,
    )
    if not tid0_end:
        raise ValueError('no tid0 branch to barrier block %s' % bar_lbl)
    t0_lines = [
        '  %%ev.flag = call %s @dx.op.cbufferLoadLegacy.i32(i32 59, %%dx.types.Handle %s, i32 32)' % (I, b0),
        '  %ev.flagx = extractvalue %dx.types.CBufRet.i32 %ev.flag, 0',
        '  %ev.two = icmp ne i32 %ev.flagx, 0',
        '  %ev.eye = icmp ne i32 %lm.dv, 0',
        '  %ev.stereo = and i1 %ev.two, %ev.eye',
        '  %%ev.mono = call %s @dx.op.cbufferLoadLegacy.f32(i32 59, %%dx.types.Handle %s, i32 0)' % (F, b12),
        '  %%ev.ma = call %s @dx.op.cbufferLoadLegacy.f32(i32 59, %%dx.types.Handle %s, i32 %d)' % (F, b12, DEPTH_COLUMN[1]),
        '  %%ev.mb = call %s @dx.op.cbufferLoadLegacy.f32(i32 59, %%dx.types.Handle %s, i32 %d)' % (F, b12, DEPTH_COLUMN[2]),
        '  %ev.maw0 = extractvalue %dx.types.CBufRet.f32 %ev.ma, 3',
        '  %ev.mbw0 = extractvalue %dx.types.CBufRet.f32 %ev.mb, 3',
        '  %ev.maw = select i1 %ev.stereo, float %ev.maw0, float 1.000000e+00',
        '  %ev.mbw = select i1 %ev.stereo, float %ev.mbw0, float 1.000000e+00',
        '  %ev.iwa = fdiv fast float 1.000000e+00, %ev.maw',
        '  %ev.iwb = fdiv fast float 1.000000e+00, %ev.mbw',
    ]
    for c in range(3):
        t0_lines += [
            '  %%ev.mc%d = extractvalue %s %%ev.mono, %d' % (c, F, c),
            '  %%ev.ma%d = extractvalue %s %%ev.ma, %d' % (c, F, c),
            '  %%ev.pa%d = fmul fast float %%ev.ma%d, %%ev.iwa' % (c, c),
            '  %%ev.la%d = select i1 %%ev.stereo, float %%ev.pa%d, float %%ev.mc%d' % (c, c, c),
            '  store float %%ev.la%d, float addrspace(3)* @cvr.el%d, align 4' % (c, c),
            '  %%ev.mb%d = extractvalue %s %%ev.mb, %d' % (c, F, c),
            '  %%ev.pb%d = fmul fast float %%ev.mb%d, %%ev.iwb' % (c, c),
            '  %%ev.lb%d = select i1 %%ev.stereo, float %%ev.pb%d, float %%ev.mc%d' % (c, c, c),
            '  store float %%ev.lb%d, float addrspace(3)* @cvr.er%d, align 4' % (c, c),
        ]
    ir = ir[:tid0_end.start()] + '\n'.join(t0_lines) + '\n' + ir[tid0_end.start():]

    # 3. At the pixel origin site, read precomputed origins from LDS and select by %lm0.l.
    last = re.search(r'(?m)^  ' + re.escape(origin[2]) + r' = .*$', ir)
    px_lines = []
    for c in range(3):
        px_lines += [
            '  %%ev.ol%d = load float, float addrspace(3)* @cvr.el%d, align 4' % (c, c),
            '  %%ev.or%d = load float, float addrspace(3)* @cvr.er%d, align 4' % (c, c),
            '  %%ev.o%d = select i1 %%lm0.l, float %%ev.ol%d, float %%ev.or%d' % (c, c, c),
        ]
    head, tail = ir[:last.end()], ir[last.end():]
    uses = 0
    for c, value in enumerate(origin):
        tail, n = re.subn(re.escape(value) + r'\b', '%%ev.o%d' % c, tail)
        uses += n
    if not uses:
        raise ValueError('b12 row 0 has no uses after its load')
    return head + '\n' + '\n'.join(px_lines) + tail


def light_merge(ir):
    b0, b1, b12 = (sm.handle(ir, 2, r) for r in (0, 1, 12))
    check(ir, b1, b12)
    x = pixel_x(ir)
    ret = return_block(ir)
    ir, tid0_lbl, bar_lbl = right_dispatch_returns(ir, b1, ret)
    ir = eye_of_pixel(ir, b1, x)
    return eye_origin(ir, b0, b12, tid0_lbl, bar_lbl)


def build(original):
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        container = ham.assemble(light_merge(ham.disassemble(original, work)), work)
    if dc.dxil_hash(container) != container[4:20]:
        raise RuntimeError('validator output hash mismatch')
    return container


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--shaders', type=Path, required=True, help='original shaders named <fnv1a>.dxil')
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--keys-from', type=Path, help='optional folder whose *.dxil filenames supply the target hashes')
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    if args.keys_from is not None:
        keys = sorted(int(p.stem, 16) for p in args.keys_from.glob('*.dxil') if len(p.stem) == 16)
    else:
        keys = sorted(sm.LIGHT_PASS)
    built = skipped = 0
    for key in keys:
        source = args.shaders / ('%016x.dxil' % key)
        if not source.exists():
            print('MISSING %016x' % key); skipped += 1; continue
        original = source.read_bytes()
        if ham.fnv1a(original) != key:
            raise RuntimeError('%s does not hash to its name' % source)
        try:
            twin = build(original)
        except (ValueError, RuntimeError) as error:
            print('SKIP %016x: %s' % (key, str(error).splitlines()[0][:160])); skipped += 1; continue
        (args.out / ('%016x.dxil' % key)).write_bytes(twin)
        built += 1
    print('built %d, skipped %d' % (built, skipped))
    return 0 if built else 1


if __name__ == '__main__':
    sys.exit(main())
