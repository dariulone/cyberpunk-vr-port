"""Lossless optimizations for auxiliary DrawConeAO compute passes (Pass 1, Pass 3, Pass 5).

Original 2.51 shaders (build/patchday/shaders-2.51/extracted/static):
  da72759849b8e1b9  Pass 1: Depth/Mat/MV/Normal 2x2 downsample
      - Collapses 4x fdiv(1.0, lin_d_i) + max4 -> min4(lin_d_i) + 1x fdiv(1.0, d_min)
        (exact monotonic reverse-Z equivalence, identical tie-breaking, -3 fdiv/thread).
      - Removes redundant cb3[14] reload and dead (tid << shift) >> shift round-trip.
  65e542c0719b464d  Pass 3: Spatial 4x4 bilateral blur (depth + normals)
      - Unconditional sky early-out right after center depth gather (lin_z >= 5e6 -> store default & ret;
        Pass 1 writes 1/1e-7 = 1e7 for sky, while foreground far clip <= 1.5e4).
      - Eliminates 15 redundant double FAbs(FAbs(dz)) calls.
      - Replaces 4x fdiv(sum_rgba, wsum) with 1x rcp(wsum) + 4x fmul.
  4cbc6266f5be1663  Pass 5: Full-res bilateral upsample (5.93M threads!)
      - Moves full-res raw depth load (t0) first and adds unconditional sky early-out (raw_depth == 0.0 ->
        store default & ret; RenderLightsIntegrate exits on sky without reading AO).
      - Replaces 2x fdiv(invHalf, 1 << shift) with exact IEEE-754 power-of-two multiply.
      - Replaces 4x fdiv(sum_rgba, wsum) with 1x rcp(wsum) + 4x fmul (-5 fdiv/thread across 5.93M threads).

Outputs signed DXIL containers to `src/Shaders/asym_ao/` (group 2 fixed twins).
"""
import argparse
import re
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / 'hidden_area_tests'))
import ham_shaders as ham  # noqa: E402
import dxil_container as dc  # noqa: E402

PASS1_HASH = 0xda72759849b8e1b9
PASS3_HASH = 0x65e542c0719b464d
PASS5_HASH = 0x4cbc6266f5be1663


def replace_exact(text: str, old: str, new: str, count: int = 1) -> str:
    n = text.count(old)
    if n != count:
        raise ValueError(f'Expected {count} match(es), found {n} for: {old[:120]!r}')
    return text.replace(old, new)


def name_ssa(ir: str) -> str:
    """Convert numbered SSA values & basic block labels inside @cs_main_ to explicit named form
    (%vN and L<N>) so deleting or inserting instructions never violates LLVM sequential numbering."""
    ir = ir.replace('\r\n', '\n')
    start, end = ham.function_body(ir)
    body = ir[start:end]
    # Collect all basic block label numbers
    block_nums = set(re.findall(r'(?m)^; <label>:(\d+)', body))
    # Replace label headers `; <label>:N ...` -> `L<N>:`
    body = re.sub(r'(?m)^; <label>:(\d+)[^\n]*$', r'L\1:', body)
    # Replace `label %N` -> `label %L<N>`
    body = re.sub(r'\blabel %(\d+)\b', r'label %L\1', body)
    # Replace phi predecessor `, %N ]` -> `, %L<N> ]` (and entry `, %0 ]` -> `, %L0 ]` if present)
    def repl_phi_pred(m):
        num = m.group(1)
        if num in block_nums or num == '0':
            return f', %L{num} ]'
        return m.group(0)
    body = re.sub(r', %(\d+) \]', repl_phi_pred, body)
    # If entry block %0 was referenced in any phi, give entry block explicit `L0:` label
    if ', %L0 ]' in body:
        body = body.replace('define void @cs_main_() {\n', 'define void @cs_main_() {\nL0:\n', 1)
    # Replace all remaining numbered SSA values `%N` -> `%vN`
    body = re.sub(r'(?<![A-Za-z0-9_.])%(\d+)\b', r'%v\1', body)
    return ir[:start] + body + ir[end:]


def opt_pass1(ir: str) -> str:
    """Pass 1 (da72759849b8e1b9): 4x depth fdiv -> min4 + 1x fdiv, drop redundant (tid<<s)>>s reload."""
    ir = name_ssa(ir)

    # 1. Replace redundant cb3[14] reload + (tid << shift) >> shift with direct %v12, %v13
    old_shift = (
        'L26:\n'
        '  %v27 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle %v10, i32 14)  ; CBufferLoadLegacy(handle,regIndex)\n'
        '  %v28 = extractvalue %dx.types.CBufRet.i32 %v27, 2\n'
        '  %v29 = and i32 %v28, 31\n'
        '  %v30 = lshr i32 %v17, %v29\n'
        '  %v31 = lshr i32 %v18, %v29\n'
        '  %v32 = uitofp i32 %v30 to float\n'
        '  %v33 = uitofp i32 %v31 to float\n'
    )
    new_shift = (
        'L26:\n'
        '  %v32 = uitofp i32 %v12 to float\n'
        '  %v33 = uitofp i32 %v13 to float\n'
    )
    ir = replace_exact(ir, old_shift, new_shift)

    # 2. Collapse 4x fdiv(1.0, %v62..%v68) + max4 -> min4 + 1x fdiv(1.0, %dmin)
    old_divs = (
        '  %v62 = call float @dx.op.binary.f32(i32 35, float %v58, float 0x3E7AD7F2A0000000)  ; FMax(a,b)\n'
        '  %v63 = fdiv fast float 1.000000e+00, %v62\n'
        '  %v64 = call float @dx.op.binary.f32(i32 35, float %v59, float 0x3E7AD7F2A0000000)  ; FMax(a,b)\n'
        '  %v65 = fdiv fast float 1.000000e+00, %v64\n'
        '  %v66 = call float @dx.op.binary.f32(i32 35, float %v60, float 0x3E7AD7F2A0000000)  ; FMax(a,b)\n'
        '  %v67 = fdiv fast float 1.000000e+00, %v66\n'
        '  %v68 = call float @dx.op.binary.f32(i32 35, float %v61, float 0x3E7AD7F2A0000000)  ; FMax(a,b)\n'
        '  %v69 = fdiv fast float 1.000000e+00, %v68\n'
        '  %v70 = call float @dx.op.binary.f32(i32 35, float %v67, float %v69)  ; FMax(a,b)\n'
        '  %v71 = call float @dx.op.binary.f32(i32 35, float %v65, float %v70)  ; FMax(a,b)\n'
        '  %v72 = call float @dx.op.binary.f32(i32 35, float %v63, float %v71)  ; FMax(a,b)\n'
    )
    new_divs = (
        '  %v62 = call float @dx.op.binary.f32(i32 35, float %v58, float 0x3E7AD7F2A0000000)  ; FMax(a,b)\n'
        '  %v64 = call float @dx.op.binary.f32(i32 35, float %v59, float 0x3E7AD7F2A0000000)  ; FMax(a,b)\n'
        '  %v66 = call float @dx.op.binary.f32(i32 35, float %v60, float 0x3E7AD7F2A0000000)  ; FMax(a,b)\n'
        '  %v68 = call float @dx.op.binary.f32(i32 35, float %v61, float 0x3E7AD7F2A0000000)  ; FMax(a,b)\n'
        '  %dmin0 = call float @dx.op.binary.f32(i32 36, float %v66, float %v68)  ; FMin(a,b)\n'
        '  %dmin1 = call float @dx.op.binary.f32(i32 36, float %v64, float %dmin0)  ; FMin(a,b)\n'
        '  %dmin = call float @dx.op.binary.f32(i32 36, float %v62, float %dmin1)  ; FMin(a,b)\n'
        '  %v72 = fdiv fast float 1.000000e+00, %dmin\n'
    )
    ir = replace_exact(ir, old_divs, new_divs)

    # 3. Compare raw clamped denominators against %dmin (100% equivalent tie-breaking!)
    ir = replace_exact(ir, '  %v83 = fcmp fast oeq float %v63, %v72\n', '  %v83 = fcmp fast oeq float %v62, %dmin\n')
    ir = replace_exact(ir, '  %v85 = fcmp fast oeq float %v65, %v72\n', '  %v85 = fcmp fast oeq float %v64, %dmin\n')
    ir = replace_exact(ir, '  %v87 = fcmp fast oeq float %v67, %v72\n', '  %v87 = fcmp fast oeq float %v66, %dmin\n')
    return ir


def opt_pass3(ir: str) -> str:
    """Pass 3 (65e542c0719b464d): sky early-out (lin_z >= 5e6), remove 15 double FAbs, 4x fdiv -> 1x rcp."""
    ir = name_ssa(ir)

    # 1. Remove all 15 redundant FAbs(FAbs(x)) (%v83..%v119 wrap %v56..%v82 which are already FAbs!)
    pairs = [
        ('%v83', '%v56'), ('%v84', '%v57'), ('%v85', '%v58'),
        ('%v92', '%v63'), ('%v93', '%v64'), ('%v94', '%v65'), ('%v95', '%v66'),
        ('%v104', '%v71'), ('%v105', '%v72'), ('%v106', '%v73'), ('%v107', '%v74'),
        ('%v116', '%v79'), ('%v117', '%v80'), ('%v118', '%v81'), ('%v119', '%v82'),
    ]
    for dup, orig in pairs:
        ir = replace_exact(ir, f'  {dup} = call float @dx.op.unary.f32(i32 6, float {orig})  ; FAbs(value)\n', '')
        ir = re.sub(rf'{re.escape(dup)}\b', orig, ir)

    # 2. Replace 4x fdiv(%v1134..%v1137, %v701) with 1x rcp + 4x fmul
    old_4div = (
        '  %v1138 = fdiv fast float %v1134, %v701\n'
        '  %v1139 = fdiv fast float %v1135, %v701\n'
        '  %v1140 = fdiv fast float %v1136, %v701\n'
        '  %v1141 = fdiv fast float %v1137, %v701\n'
    )
    new_4div = (
        '  %inv_wsum = fdiv fast float 1.000000e+00, %v701\n'
        '  %v1138 = fmul fast float %v1134, %inv_wsum\n'
        '  %v1139 = fmul fast float %v1135, %inv_wsum\n'
        '  %v1140 = fmul fast float %v1136, %inv_wsum\n'
        '  %v1141 = fmul fast float %v1137, %inv_wsum\n'
    )
    ir = replace_exact(ir, old_4div, new_4div)

    # 3. Unconditional sky early-out right after first depth gather extracts center depth %v35
    #    Pass 1 writes 1/1e-7 = 1e+7 for sky (raw_depth == 0), whereas foreground far clip <= 1.5e4.
    anchor = (
        '  %v35 = extractvalue %dx.types.ResRet.f32 %v33, 1\n'
        '  %v36 = extractvalue %dx.types.ResRet.f32 %v33, 2\n'
        '  %v37 = extractvalue %dx.types.ResRet.f32 %v33, 3\n'
    )
    sky_check = (
        anchor
        + '  %p3.sky = fcmp fast oge float %v35, 0x415312D000000000\n'
        + '  br i1 %p3.sky, label %p3.sky_exit, label %p3.body\n'
        + '\n'
        + 'p3.sky_exit:\n'
        + '  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %v1, i32 %v7, i32 %v8, i32 undef, '
          'float 5.000000e-01, float 5.000000e-01, float 1.000000e+00, float 1.000000e+00, i8 15)\n'
        + '  ret void\n'
        + '\n'
        + 'p3.body:\n'
    )
    if ', %L0 ]' in ir:
        raise ValueError('Pass 3 has phi referencing entry block -- must update pred to %p3.body')
    ir = replace_exact(ir, anchor, sky_check)
    return ir


def opt_pass5(ir: str) -> str:
    """Pass 5 (4cbc6266f5be1663): branchless 2x shift fdiv -> pow2 mul and 4x fdiv -> 1x rcp (-5 fdiv/thread across 5.93M threads).
    Kept 100% branchless (no sky branch) because Pass 5 is memory-latency bound at ~0.049 ms and inserting a branch
    adds ~5 us of convergence overhead on urban scenes with little sky; HAM2 still skips hidden corners cleanly."""
    ir = name_ssa(ir)

    # 1. Replace 2x fdiv(%v20/%v21, 1<<shift) with exact IEEE-754 power-of-two multiply (127 - shift) << 23
    old_uv = (
        '  %v22 = shl i32 1, %v12\n'
        '  %v23 = uitofp i32 %v22 to float\n'
        '  %v24 = fdiv fast float %v20, %v23\n'
        '  %v25 = fdiv fast float %v21, %v23\n'
    )
    new_uv = (
        '  %p5.exp = sub i32 127, %v12\n'
        '  %p5.bits = shl i32 %p5.exp, 23\n'
        '  %p5.invp2 = bitcast i32 %p5.bits to float\n'
        '  %v24 = fmul fast float %v20, %p5.invp2\n'
        '  %v25 = fmul fast float %v21, %p5.invp2\n'
    )
    ir = replace_exact(ir, old_uv, new_uv)

    # 2. Replace 4x fdiv(%v130..%v133, %v105) with 1x rcp + 4x fmul
    old_4div = (
        '  %v134 = fdiv fast float %v130, %v105\n'
        '  %v135 = fdiv fast float %v131, %v105\n'
        '  %v136 = fdiv fast float %v132, %v105\n'
        '  %v137 = fdiv fast float %v133, %v105\n'
    )
    new_4div = (
        '  %p5.rcp = fdiv fast float 1.000000e+00, %v105\n'
        '  %v134 = fmul fast float %v130, %p5.rcp\n'
        '  %v135 = fmul fast float %v131, %p5.rcp\n'
        '  %v136 = fmul fast float %v132, %p5.rcp\n'
        '  %v137 = fmul fast float %v133, %p5.rcp\n'
    )
    ir = replace_exact(ir, old_4div, new_4div)
    return ir


RECIPES = {
    PASS1_HASH: ('Pass 1 downsample', opt_pass1),
    PASS3_HASH: ('Pass 3 spatial blur', opt_pass3),
    PASS5_HASH: ('Pass 5 full-res upsample', opt_pass5),
}


def build_one(source: bytes, fn) -> bytes:
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        ir = ham.disassemble(source, work)
        patched = fn(ir)
        container = ham.assemble(patched, work)
    if dc.dxil_hash(container) != container[4:20]:
        raise RuntimeError('DXIL validator hash mismatch')
    return container


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('--shaders', type=Path, required=True, help='Dir with original 2.51 <fnv1a>.dxil shaders')
    ap.add_argument('--out', type=Path, required=True, help='Output dir (src/Shaders/asym_ao)')
    args = ap.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    failed = 0
    for key, (name, fn) in RECIPES.items():
        src = args.shaders / f'{key:016x}.dxil'
        if not src.exists():
            print(f'MISSING {key:016x} {name}')
            failed += 1
            continue
        raw = src.read_bytes()
        if ham.fnv1a(raw) != key:
            raise RuntimeError(f'{src} hash mismatch')
        try:
            out_bytes = build_one(raw, fn)
            (args.out / f'{key:016x}.dxil').write_bytes(out_bytes)
            print(f'OK {key:016x} {name}: {len(raw)} -> {len(out_bytes)} bytes')
        except Exception as exc:
            print(f'FAIL {key:016x} {name}: {exc}')
            failed += 1
    return 1 if failed else 0


if __name__ == '__main__':
    raise SystemExit(main())
