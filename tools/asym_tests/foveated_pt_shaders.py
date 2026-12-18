"""Layer unbiased / SHARC-backed eye-tracked foveation onto Cyberpunk 2077 2.51 Path Tracing
DXR RayGen libraries via the shared 3312 B -> 3328 B gCommonConstants (cb6[207]):

  30 non-SHARC-update rgs_reference_main DXR libraries (layered on stereo_rt eye_origin+fog_origin):
    - Lever 1a (Subfamily 2 — 8 active 1-thread/px GIR=Y shaders, incl. 60b2b9d2b95e51e9 / c3f16e45c8c812a9):
      Whole-warp 16x16-block-aligned 2x1 (50%), 2x2 (75%), and far-periphery 4x2 (87.5%) / 4x4 (93.75%) spatial compaction:
        * Guarded to full 16x16 interior tiles (px < (W & ~15) && py < (H & ~15)); right/bottom partial strips stay 1x1.
        * 2x1 mode: rows (py & 8) != 0 exit warp-uniformly in bb %0 (50% whole-warp retirement even on 4x8 warps);
          surviving top-8 rows map even px -> (px, py) and odd px -> (px-1, py+8), duplicating all diffuseImage,
          reflectionImage, and 16x16-tiled giReservoirs stores across the 2x1 pair (index +1).
        * 2x2 mode: rows (py & 12) != 0 exit warp-uniformly in bb %0 (75% whole-warp retirement on 8x4 warps);
          surviving top-4 rows replicate all diffuseImage, reflectionImage, and giReservoirs stores across the 2x2 quad.
        * Far-periphery ring (Mode 2, r > r_far from cb6[207].w): opt-in 4x2 (16x16-tile aligned) or 4x4
          (32x16-macro-tile aligned) compaction (default PtFarMode=0 stays at 2x2 outer to avoid the 4x4
          wet-asphalt firefly regression).
        * Mode 1 (Balanced):    fovea 1x1, mid 1x1, outer 2x1.
        * Mode 2 (Performance): fovea 1x1, mid 2x1, outer 2x2 (optional far 4x2/4x4 via cb6[207].w).
    - Lever 1b (Subfamily 1a — 6 lshr1, GIR=N shaders):
      Whole-warp Y-strip 2-SPP -> 1-SPP compaction: bottom 4 rows of each 8-row strip retire 32/32 lanes in bb %0;
      surviving odd lanes remap py_eff = py + 4 and take the shader's built-in 1-thread stochastic lobe branch.
    - Lever 1c (Subfamily 3 — 12 dynamic-SPP cb6[188].y shaders):
      Caps all 8 cb6[188].y reads to min(spp, 1) and forces stochastic 1/spp lobe selection.
    - Lever 2 (Unbiased Bounce-1+ Russian Roulette, 30/30):
      At bounce-loop latch, hashes loop RNG (decorrelated from bounce-1 LCG) and keeps bounce 1+ with:
      * Mode 1 (Balanced):    fovea 1.0, mid 0.667 (inv 1.5), outer 0.50 (inv 2.0)
      * Mode 2 (Performance): fovea 1.0, mid 0.50 (inv 2.0), outer 0.333 (inv 3.0)
      Survivors scale the 3 loop-carried FP16 throughput registers by inv_p (clamped <= 65504.0).
    - Lever 3a (SHARC Radiance Cache Early Termination, 15/15 SHARC=QUERY):
      Always preserves `diffAny` so glossy/mirror reflections stay clean:
      * Mode 1 (Balanced):    mid halves distance guard (0.5x); outer skips distance guard when sampleCount > 8.
      * Mode 2 (Performance): mid quarters distance guard (0.25x); outer skips distance guard when sampleCount > 8.
    - Lever 3b (Unbiased ReGIR RIS Candidate Cap cb6[194].z, 30/30):
      Caps loop bound (site #2) and post-loop RIS normalization (site #3) to min(M, cap):
      * Mode 1 (Balanced):    mid 4, outer 2
      * Mode 2 (Performance): mid 2, outer 1

Note:
  - The 4 Patch 2.51 SHARC=UPDATE world-space libraries (155070efb90dd9ba, 5681474685e0e034,
    960d6dded46fb78f, b590d15dd336d2ca) are intentionally untouched so the global radiance cache stays full quality.
  - RTXDI spatial resampling (`daaa30290bfe1178`) is foveated separately via whole-warp 32x16 compaction in
    `foveated_rtxdi_spatial_shaders.py` (reducing spatial neighbor tap count per pixel regressed downstream
    shadow-ray BVH coherence, whereas whole-warp compaction preserves full spatial reuse for surviving blocks).

All 30 shaders are bit-exact native when cb6[207].z lacks the 0x46525400 ("FRT\\0") magic tag or mode == 0.
"""
import argparse
import mmap
import re
import struct
import subprocess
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
import foveated_rt_trace_shaders as frt  # noqa: E402

DEFAULT_CACHE = frt.DEFAULT_CACHE

# 4 Patch 2.51 SHARC=UPDATE world-space shaders (1/5 stride, populate global radiance cache) — NEVER degrade.
SHARC_UPDATE_HASHES = {
    '155070efb90dd9ba',
    '5681474685e0e034',
    '960d6dded46fb78f',
    'b590d15dd336d2ca',
}

# 6 Patch 2.51 Subfamily 1a (2-thread/px lshr1, GIR=N) shaders — safe for warp-compacted Y-strip 1-SPP remap.
LSHR1_GIRN_HASHES = {
    'b9d12fbd75722c37',
    '763ea674d6ea5192',
    'c29b2d0497f2bf12',
    'd317cc11c1383f13',
    '00e617e7c984ac24',
    'd8877f531512296e',
}

# 8 Patch 2.51 Subfamily 2 (1-thread/px, GIR=Y, const<2) shaders — active live PT+DLSS-RR shaders!
SUBFAMILY2_HASHES = {
    'c3f16e45c8c812a9',
    '47af239536353177',
    '46dd43573261227d',
    '49a07b724288814f',
    '60b2b9d2b95e51e9',
    'c0146ff416031e84',
    '96336fb5cd0e8981',
    '5dee5f2c353bdebc',
}

# 30 Patch 2.51 non-SHARC-update rgs_reference_main DXR libraries (in origin/main:src/Shaders/stereo_rt/).
PT_RAYGEN_HASHES = [
    '00e617e7c984ac24', '04cde36b5f2471fa', '0bf38f3e14de4c70', '0c440cd613181660',
    '1143f32a15a36f1e', '2da226ee4672deea', '354d55504ac2faa6', '46dd43573261227d',
    '47af239536353177', '49a07b724288814f', '4bcbc7c6f955db95', '5dee5f2c353bdebc',
    '60b2b9d2b95e51e9', '687fb44da1b268eb', '73c548f92886fc3f', '763ea674d6ea5192',
    '79c212b71bb8a0c2', '7bf57f9b06253b1f', '96336fb5cd0e8981', 'a09d1976c8ed07e2',
    'a8c771049e4705a5', 'ae2edeffbec690f7', 'b6cdbe778b9fb05f', 'b9d12fbd75722c37',
    'c0146ff416031e84', 'c29b2d0497f2bf12', 'c3f16e45c8c812a9', 'cff1d0efaf9e0a65',
    'd317cc11c1383f13', 'd8877f531512296e',
]
assert len(PT_RAYGEN_HASHES) == 30, f'Expected 30 PT RayGens, got {len(PT_RAYGEN_HASHES)}'
assert SHARC_UPDATE_HASHES.isdisjoint(PT_RAYGEN_HASHES), 'SHARC=UPDATE shaders must never be in PT_RAYGEN_HASHES'


def flt(v: float) -> str:
    return frt.flt(v)


def load_from_cache(cache_path: Path, wanted: set[str]) -> dict[str, bytes]:
    """Scan a Cyberpunk 2077 shader cache for raw DXBC containers matching `wanted` FNV-1a64 hashes."""
    found: dict[str, bytes] = {}
    with open(cache_path, 'rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as mm:
        mm_size = mm.size()
        pos = 0
        while len(found) < len(wanted):
            i = mm.find(b'DXBC', pos)
            if i < 0 or i + 32 > mm_size:
                break
            ver, size, parts = struct.unpack_from('<III', mm, i + 20)
            if ver == 1 and 1 <= parts <= 32 and 32 < size < (16 << 20) and i + size <= mm_size:
                c = bytes(mm[i:i + size])
                h = f'{ham.fnv1a(c):016x}'
                if h in wanted and h not in found:
                    if dc.dxil_hash(c) != c[4:20]:
                        raise RuntimeError(f'{cache_path}: DXBC digest mismatch for {h}')
                    found[h] = c
                pos = i + size
                continue
            pos = i + 4
    missing = wanted - set(found)
    if missing:
        raise RuntimeError(f'Missing shaders in {cache_path}: {sorted(missing)}')
    return found


def load_raw_sources(hashes: list[str], *, cache_path: Path, src_dir: Path | None) -> dict[str, bytes]:
    """Load hash-verified raw Patch 2.51 DXBC originals from `--src-dir` (falling back to `--cache`)."""
    blobs: dict[str, bytes] = {}
    missing_local: set[str] = set()
    for h in hashes:
        raw = None
        if src_dir is not None:
            for name in (f'{h}.dxil', f'lib_{h}.dxil'):
                p = src_dir / name
                if p.is_file():
                    raw = p.read_bytes()
                    frt.verify_source_dxbc(raw, h, str(p))
                    break
        if raw is not None:
            blobs[h] = raw
        else:
            missing_local.add(h)
    if missing_local:
        blobs.update(load_from_cache(cache_path, missing_local))
    return blobs


def load_git_blob(ref: str, rel_path: str) -> bytes:
    res = subprocess.run(
        ['git', 'show', f'{ref}:{rel_path}'],
        cwd=str(ROOT),
        capture_output=True,
        check=True,
    )
    return res.stdout


def ensure_dispatch_rays_dims_decl(ir: str) -> str:
    """Ensure `@dx.op.dispatchRaysDimensions.i32` is declared with the module's readnone/readonly attribute group."""
    if '@dx.op.dispatchRaysDimensions.i32' in ir:
        return ir
    m = re.search(r'(?m)^declare i32 @dx\.op\.dispatchRaysIndex\.i32\(i32, i8\)( #\d+)?$', ir)
    if not m:
        raise ValueError('Could not locate @dx.op.dispatchRaysIndex.i32 declaration')
    attr = m.group(1) or ''
    decl = f'declare i32 @dx.op.dispatchRaysDimensions.i32(i32, i8){attr}'
    return ir[:m.end()] + '\n' + decl + ir[m.end():]


def verify_dxr_remaps() -> None:
    """Exhaustively prove all 4 DXR compaction tiers are 8x4-warp-uniform, bijective, and intra-16x16."""
    specs = [
        (1, 2, 1, 16, 16, lambda px, py: (py & 8) != 0,
         lambda px, py: (px & ~1, py + ((px & 1) << 3))),
        (2, 2, 2, 16, 16, lambda px, py: (py & 12) != 0,
         lambda px, py: ((px & ~3) + ((px & 1) << 1), (py & ~15) + ((px & 2) << 2) + ((py & 3) << 1))),
        (3, 4, 2, 16, 16, lambda px, py: (px & 8) != 0 or (py & 12) != 0,
         lambda px, py: ((px & ~15) + ((px & 3) << 2), (py & ~15) + ((px & 4) << 1) + ((py & 3) << 1))),
        (4, 4, 4, 32, 16, lambda px, py: (px & 24) != 0 or (py & 12) != 0,
         lambda px, py: ((px & ~31) + ((px & 7) << 2), (py & ~15) + ((py & 3) << 2))),
    ]
    for tier, bw, bh, tw, th, skip_fn, map_fn in specs:
        # Verify 8x4 warp uniformity of skip_fn across the tile.
        for wy in range(0, th, 4):
            for wx in range(0, tw, 8):
                vals = {skip_fn(wx + dx, wy + dy) for dy in range(4) for dx in range(8)}
                assert len(vals) == 1, f'tier {tier}: non-uniform 8x4 warp at ({wx},{wy})'
        seen: set[tuple[int, int]] = set()
        survivors = 0
        for py in range(th):
            for px in range(tw):
                if skip_fn(px, py):
                    continue
                survivors += 1
                ex, ey = map_fn(px, py)
                assert ex % bw == 0 and ey % bh == 0, f'tier {tier}: unaligned ({ex},{ey})'
                assert (ex & 15) + bw <= 16 and (ey & 15) + bh <= 16, f'tier {tier}: crosses 16x16 at ({ex},{ey})'
                for dy in range(bh):
                    for dx in range(bw):
                        pt = (ex + dx, ey + dy)
                        assert pt not in seen, f'tier {tier}: overlap at {pt}'
                        seen.add(pt)
        total = tw * th
        assert survivors == total // (bw * bh), f'tier {tier}: unexpected survivors {survivors}'
        assert len(seen) == total, f'tier {tier}: covered {len(seen)}/{total} pixels'


def extract_rgs_span(ir: str) -> tuple[int, int]:
    m = re.search(r'define void @[^\n]*rgs_reference_main[^\n]*\{.*?\n\}', ir, re.S)
    if not m:
        raise ValueError('Could not locate rgs_reference_main function')
    return m.start(), m.end()


def enclosing_block_label(fn: str, pos: int) -> str:
    """Return the LLVM IR label (e.g. '%1086' or '%fov.foo') of the basic block containing `pos`."""
    prefix = fn[:pos]
    m_all = list(re.finditer(r'(?m)^(?:; <label>:(\d+)|([A-Za-z0-9_.]+):)', prefix))
    if not m_all:
        return '%0'
    last = m_all[-1]
    return f'%{last.group(1) or last.group(2)}'


def rewrite_phi_preds(fn: str, old_label: str, new_label: str) -> str:
    """Update all phi incoming edges referencing `old_label` to reference `new_label`."""
    # Phi syntax: `[ <val>, %old_label ]`
    return re.sub(
        rf'(\[ [^\]\n]+, ){re.escape(old_label)}( \])',
        rf'\1{new_label}\2',
        fn,
    )


def emit_3ring_dxr_compaction(
    *,
    px_reg: str,
    py_reg: str,
    wi_reg: str,
    can_reg: str,
    far_shift: int,
    ret_label: str,
    dx_reg: str | None = None,
    tile_off_reg: str | None = None,
) -> list[str]:
    """Emit unified 3-ring whole-warp compaction (1x1 / 2x1 / 2x2 / 8x4-aligned 4x2 / 32x16-aligned 4x4)
    and leave `%fov.tier` (0..4), `%fov.do_dup`, `%fov.px_eff`, `%fov.py_eff` live in `%fov.bb0_cont`."""
    inv_u16 = flt(1.0 / 65535.0)
    dx_chk = dx_reg if dx_reg is not None else px_reg
    lines = [
        '  %fov.w_raw = extractvalue %dx.types.CBufRet.i32 %fov.r207, 3',
        '  %fov.w_ctl = select i1 %fov.tag_ok, i32 %fov.w_raw, i32 0',
        '  %fov.rfar_i = and i32 %fov.w_ctl, 65535',
        '  %fov.rfar_f = uitofp i32 %fov.rfar_i to float',
        f'  %fov.rfar = fmul fast float %fov.rfar_f, {inv_u16}',
        '  %fov.rfar2 = fmul fast float %fov.rfar, %fov.rfar',
        f'  %fov.fm_s = lshr i32 %fov.w_ctl, {far_shift}',
        '  %fov.far_mode = and i32 %fov.fm_s, 15',
        '  %fov.want_4x2 = icmp eq i32 %fov.far_mode, 1',
        '  %fov.want_4x4 = icmp uge i32 %fov.far_mode, 2',
        '  %fov.far_16 = fcmp fast ogt float %fov.d2, %fov.rfar2',
        f'  %fov.bx32 = and i32 {px_reg}, -32',
        '  %fov.cx32 = add i32 %fov.bx32, 16',
        '  %fov.cx32f = sitofp i32 %fov.cx32 to float',
        '  %fov.u32 = fmul fast float %fov.cx32f, %fov.inv_w',
        '  %fov.du32 = fsub fast float %fov.u32, %fov.gu',
        '  %fov.du32_2 = fmul fast float %fov.du32, %fov.du32',
        '  %fov.d2_32 = fadd fast float %fov.du32_2, %fov.dv2',
        '  %fov.out_32 = fcmp fast ogt float %fov.d2_32, %fov.rout2',
        '  %fov.far_32 = fcmp fast ogt float %fov.d2_32, %fov.rfar2',
        '  %fov.far_32_ok = and i1 %fov.out_32, %fov.far_32',
        f'  %fov.w32 = and i32 {wi_reg}, -32',
        f'  %fov.in_w32 = icmp ult i32 {px_reg}, %fov.w32',
        # Guard against tiled / partial-edge DXR dispatches via DispatchRaysDimensions.xy and tile_off alignment.
        '  %fov.dx_dim = call i32 @dx.op.dispatchRaysDimensions.i32(i32 146, i8 0)',
        '  %fov.dy_dim = call i32 @dx.op.dispatchRaysDimensions.i32(i32 146, i8 1)',
        '  %fov.dx_dim16 = and i32 %fov.dx_dim, -16',
        '  %fov.dy_dim16 = and i32 %fov.dy_dim, -16',
        '  %fov.dx_dim32 = and i32 %fov.dx_dim, -32',
        f'  %fov.in_dx16 = icmp ult i32 {dx_chk}, %fov.dx_dim16',
        f'  %fov.in_dy16 = icmp ult i32 {py_reg}, %fov.dy_dim16',
        '  %fov.in_dim16 = and i1 %fov.in_dx16, %fov.in_dy16',
        f'  %fov.in_dx32 = icmp ult i32 {dx_chk}, %fov.dx_dim32',
    ]
    if tile_off_reg is not None:
        lines.extend([
            f'  %fov.toff15 = and i32 {tile_off_reg}, 15',
            '  %fov.toff16_ok = icmp eq i32 %fov.toff15, 0',
            f'  %fov.can_16_a = and i1 {can_reg}, %fov.in_dim16',
            '  %fov.can_16 = and i1 %fov.can_16_a, %fov.toff16_ok',
            f'  %fov.toff31 = and i32 {tile_off_reg}, 31',
            '  %fov.toff_ok = icmp eq i32 %fov.toff31, 0',
            '  %fov.in_32_a = and i1 %fov.in_w32, %fov.in_dx32',
            '  %fov.in_32 = and i1 %fov.in_32_a, %fov.toff_ok',
            '  %fov.can_32 = and i1 %fov.can_16, %fov.in_32',
        ])
    else:
        lines.extend([
            f'  %fov.can_16 = and i1 {can_reg}, %fov.in_dim16',
            '  %fov.in_32 = and i1 %fov.in_w32, %fov.in_dx32',
            '  %fov.can_32 = and i1 %fov.can_16, %fov.in_32',
        ])
    lines.extend([
        '  %fov.m2_f44 = and i1 %fov.m2, %fov.want_4x4',
        '  %fov.f44_r = and i1 %fov.m2_f44, %fov.far_32_ok',
        '  %fov.do_4x4 = and i1 %fov.f44_r, %fov.can_32',
        '  %fov.m2_f42 = and i1 %fov.m2_out, %fov.want_4x2',
        '  %fov.f42_r = and i1 %fov.m2_f42, %fov.far_16',
        '  %fov.do_4x2 = and i1 %fov.f42_r, %fov.can_16',
        '  %fov.any_far = or i1 %fov.do_4x4, %fov.do_4x2',
        '  %fov.not_far = xor i1 %fov.any_far, true',
        '  %fov.not_out = xor i1 %fov.out, true',
        '  %fov.m2_mid_only = and i1 %fov.m2_mid, %fov.not_out',
        '  %fov.do_2x1_raw = or i1 %fov.m1_out, %fov.m2_mid_only',
        '  %fov.do_2x1_c = and i1 %fov.do_2x1_raw, %fov.can_16',
        '  %fov.do_2x1 = and i1 %fov.do_2x1_c, %fov.not_far',
        '  %fov.do_2x2_c = and i1 %fov.m2_out, %fov.can_16',
        '  %fov.do_2x2 = and i1 %fov.do_2x2_c, %fov.not_far',
        '  %fov.t1 = select i1 %fov.do_2x1, i32 1, i32 0',
        '  %fov.t2 = select i1 %fov.do_2x2, i32 2, i32 %fov.t1',
        '  %fov.t3 = select i1 %fov.do_4x2, i32 3, i32 %fov.t2',
        '  %fov.tier = select i1 %fov.do_4x4, i32 4, i32 %fov.t3',
        '  %fov.do_dup = icmp ne i32 %fov.tier, 0',
        # Whole-warp early exit aligned to NVIDIA 8x4 DXR warps:
        #   2x1 -> (py & 8) != 0                      (50%    retirement)
        #   2x2 -> (py & 12) != 0                     (75%    retirement)
        #   4x2 -> (px & 8) != 0 || (py & 12) != 0    (87.5%  retirement = 1 full 32/32 warp per 16x16)
        #   4x4 -> (px & 24) != 0 || (py & 12) != 0   (93.75% retirement = 1 full 32/32 warp per 32x16)
        f'  %fov.y8 = and i32 {py_reg}, 8',
        '  %fov.y8_nz = icmp ne i32 %fov.y8, 0',
        f'  %fov.y12 = and i32 {py_reg}, 12',
        '  %fov.y12_nz = icmp ne i32 %fov.y12, 0',
        f'  %fov.x8 = and i32 {px_reg}, 8',
        '  %fov.x8_nz = icmp ne i32 %fov.x8, 0',
        f'  %fov.x24 = and i32 {px_reg}, 24',
        '  %fov.x24_nz = icmp ne i32 %fov.x24, 0',
        '  %fov.sk42_c = or i1 %fov.x8_nz, %fov.y12_nz',
        '  %fov.sk44_c = or i1 %fov.x24_nz, %fov.y12_nz',
        '  %fov.sk1 = and i1 %fov.do_2x1, %fov.y8_nz',
        '  %fov.sk2 = and i1 %fov.do_2x2, %fov.y12_nz',
        '  %fov.sk3 = and i1 %fov.do_4x2, %fov.sk42_c',
        '  %fov.sk4 = and i1 %fov.do_4x4, %fov.sk44_c',
        '  %fov.sk12 = or i1 %fov.sk1, %fov.sk2',
        '  %fov.sk34 = or i1 %fov.sk3, %fov.sk4',
        '  %fov.skip_warp = or i1 %fov.sk12, %fov.sk34',
        f'  br i1 %fov.skip_warp, label {ret_label}, label %fov.bb0_cont',
        '',
        'fov.bb0_cont:',
        # 2x1 remap (py&8 == 0):
        f'  %fov.x_odd = and i32 {px_reg}, 1',
        f'  %fov.px_2x1 = and i32 {px_reg}, -2',
        '  %fov.y_add8 = shl nuw nsw i32 %fov.x_odd, 3',
        f'  %fov.py_2x1 = add i32 {py_reg}, %fov.y_add8',
        # 2x2 remap (py&12 == 0):
        f'  %fov.x4 = and i32 {px_reg}, -4',
        '  %fov.q0_2 = shl nuw nsw i32 %fov.x_odd, 1',
        '  %fov.px_2x2 = add i32 %fov.x4, %fov.q0_2',
        f'  %fov.y16 = and i32 {py_reg}, -16',
        f'  %fov.q1_bit = and i32 {px_reg}, 2',
        '  %fov.q1_8 = shl nuw nsw i32 %fov.q1_bit, 2',
        f'  %fov.r3 = and i32 {py_reg}, 3',
        '  %fov.r3_2 = shl nuw nsw i32 %fov.r3, 1',
        '  %fov.py_2x2_a = add i32 %fov.y16, %fov.q1_8',
        '  %fov.py_2x2 = add i32 %fov.py_2x2_a, %fov.r3_2',
        # 4x2 remap (px&8 == 0 && py&12 == 0 -> lx in 0..7, ly in 0..3):
        f'  %fov.x16 = and i32 {px_reg}, -16',
        f'  %fov.lx3 = and i32 {px_reg}, 3',
        '  %fov.lx3_4 = shl nuw nsw i32 %fov.lx3, 2',
        '  %fov.px_4x2 = add i32 %fov.x16, %fov.lx3_4',
        f'  %fov.lx4 = and i32 {px_reg}, 4',
        '  %fov.lx4_8 = shl nuw nsw i32 %fov.lx4, 1',
        '  %fov.py_4x2_a = add i32 %fov.y16, %fov.lx4_8',
        '  %fov.py_4x2 = add i32 %fov.py_4x2_a, %fov.r3_2',
        # 4x4 remap (32x16 macro-tile: px&24 == 0 && py&12 == 0 -> mx in 0..7, my in 0..3):
        f'  %fov.mx7 = and i32 {px_reg}, 7',
        '  %fov.mx7_4 = shl nuw nsw i32 %fov.mx7, 2',
        '  %fov.px_4x4 = add i32 %fov.bx32, %fov.mx7_4',
        '  %fov.r3_4 = shl nuw nsw i32 %fov.r3, 2',
        '  %fov.py_4x4 = add i32 %fov.y16, %fov.r3_4',
        # Select effective coordinates (tier 0 -> native px_reg, py_reg):
        f'  %fov.px_s1 = select i1 %fov.do_2x1, i32 %fov.px_2x1, i32 {px_reg}',
        '  %fov.px_s2 = select i1 %fov.do_2x2, i32 %fov.px_2x2, i32 %fov.px_s1',
        '  %fov.px_s3 = select i1 %fov.do_4x2, i32 %fov.px_4x2, i32 %fov.px_s2',
        '  %fov.px_eff = select i1 %fov.do_4x4, i32 %fov.px_4x4, i32 %fov.px_s3',
        f'  %fov.py_s1 = select i1 %fov.do_2x1, i32 %fov.py_2x1, i32 {py_reg}',
        '  %fov.py_s2 = select i1 %fov.do_2x2, i32 %fov.py_2x2, i32 %fov.py_s1',
        '  %fov.py_s3 = select i1 %fov.do_4x2, i32 %fov.py_4x2, i32 %fov.py_s2',
        '  %fov.py_eff = select i1 %fov.do_4x4, i32 %fov.py_4x4, i32 %fov.py_s3',
    ])
    return lines


def emit_1d_dup_loop(prefix: str, orig_text: str, body_ir: str) -> str:
    """Wrap `orig_text` with a warp-uniform 1D counted loop replicating `(dx, dy)` for `%fov.tier` in 1..4."""
    l_pre = f'{prefix}.pre'
    l_loop = f'{prefix}.loop'
    l_done = f'{prefix}.done'
    return (
        orig_text
        + f'  br i1 %fov.do_dup, label %{l_pre}, label %{l_done}\n\n'
        + f'{l_pre}:\n'
        + f'  %{prefix}.is4 = icmp uge i32 %fov.tier, 3\n'
        + f'  %{prefix}.xsh = select i1 %{prefix}.is4, i32 2, i32 1\n'
        + f'  %{prefix}.xmsk = select i1 %{prefix}.is4, i32 3, i32 1\n'
        + f'  %{prefix}.cnt = shl i32 1, %fov.tier\n'
        + f'  br label %{l_loop}\n\n'
        + f'{l_loop}:\n'
        + f'  %{prefix}.k = phi i32 [ 1, %{l_pre} ], [ %{prefix}.kn, %{l_loop} ]\n'
        + f'  %{prefix}.dx = and i32 %{prefix}.k, %{prefix}.xmsk\n'
        + f'  %{prefix}.dy = lshr i32 %{prefix}.k, %{prefix}.xsh\n'
        + body_ir
        + f'  %{prefix}.kn = add nuw nsw i32 %{prefix}.k, 1\n'
        + f'  %{prefix}.more = icmp ult i32 %{prefix}.kn, %{prefix}.cnt\n'
        + f'  br i1 %{prefix}.more, label %{l_loop}, label %{l_done}\n\n'
        + f'{l_done}:\n'
    )


def duplicate_sub2_texture_stores(fn: str, shader_hash: str) -> tuple[str, int]:
    """Duplicate every textureStore(h, %fov.px_eff, %fov.py_eff, ...) group across 2x1 / 2x2 / 4x2 / 4x4."""
    store_pat = re.compile(
        r'(?:  %\d+ = call %dx\.types\.Handle @"dx\.op\.createHandleForLib\.class\.RWTexture2D[^\n]+\n)?'
        r'  call void @dx\.op\.textureStore\.f32\(i32 67, %dx\.types\.Handle (%\d+), i32 %fov\.px_eff, i32 %fov\.py_eff,([^\n]+)\)\n'
    )
    matches = list(store_pat.finditer(fn))
    if len(matches) not in (4, 5):
        raise ValueError(f'{shader_hash}: expected 4 or 5 textureStore calls, got {len(matches)}')

    groups: list[list[re.Match]] = []
    for m in matches:
        if groups and m.start() == groups[-1][-1].end():
            groups[-1].append(m)
        else:
            groups.append([m])

    for g_idx in range(len(groups) - 1, -1, -1):
        grp = groups[g_idx]
        g_start, g_end = grp[0].start(), grp[-1].end()
        orig_label = enclosing_block_label(fn, g_start)
        orig_text = fn[g_start:g_end]
        p = f'fov.ts{g_idx}'
        body_lines = [
            f'  %{p}.tx = add i32 %fov.px_eff, %{p}.dx',
            f'  %{p}.ty = add i32 %fov.py_eff, %{p}.dy',
        ]
        for m in grp:
            h_reg, rest = m.group(1), m.group(2)
            body_lines.append(
                f'  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle {h_reg}, i32 %{p}.tx, i32 %{p}.ty,{rest})'
            )
        replacement = emit_1d_dup_loop(p, orig_text, '\n'.join(body_lines) + '\n')
        fn = fn[:g_start] + replacement + fn[g_end:]
        fn = rewrite_phi_preds(fn, orig_label, f'%{p}.done')

    return fn, len(matches)


def duplicate_sub2_gir_stores(fn: str, shader_hash: str) -> tuple[str, int]:
    """Duplicate all 4 giReservoirs 5-store groups across 16x16-tiled offsets `(dy << 4) | dx`."""
    gir_pat = re.compile(
        r'(  (%\d+) = call %dx\.types\.Handle @"dx\.op\.createHandleForLib\.class\.RWStructuredBuffer<RTXDI_PackedGIReservoir>"[^\n]+\n)'
        r'((?:  call void @dx\.op\.rawBufferStore\.\w+\(i32 140, %dx\.types\.Handle \2, i32 (%\d+),[^\n]+\n){5})'
    )
    matches = list(gir_pat.finditer(fn))
    if len(matches) != 4:
        raise ValueError(f'{shader_hash}: expected 4 giReservoirs 5-store groups, got {len(matches)}')

    for g_idx in range(len(matches) - 1, -1, -1):
        m = matches[g_idx]
        g_start, g_end = m.start(), m.end()
        orig_label = enclosing_block_label(fn, g_start)
        orig_text = m.group(0)
        h_reg = m.group(2)
        stores_block = m.group(3)
        m_idx = re.search(
            rf'rawBufferStore\.\w+\(i32 140, %dx\.types\.Handle {re.escape(h_reg)}, i32 (%\d+),',
            stores_block,
        )
        if not m_idx:
            raise ValueError(f'{shader_hash}: could not extract giReservoirs index reg')
        idx_reg = m_idx.group(1)
        p = f'fov.gir{g_idx}'
        shifted = frt.replace_exact(
            stores_block,
            f'%dx.types.Handle {h_reg}, i32 {idx_reg},',
            f'%dx.types.Handle {h_reg}, i32 %{p}.idx,',
            count=5,
        )
        body_ir = (
            f'  %{p}.dy16 = shl nuw nsw i32 %{p}.dy, 4\n'
            + f'  %{p}.off = or i32 %{p}.dy16, %{p}.dx\n'
            + f'  %{p}.idx = add i32 {idx_reg}, %{p}.off\n'
            + shifted
        )
        replacement = emit_1d_dup_loop(p, orig_text, body_ir)
        fn = fn[:g_start] + replacement + fn[g_end:]
        fn = rewrite_phi_preds(fn, orig_label, f'%{p}.done')

    return fn, len(matches)


def emit_empty_gir_stores(gir_handle: str, idx_reg: str) -> list[str]:
    """Store an empty all-zero `RTXDI_PackedGIReservoir` (age=0, M=0, weightSum=0) at `idx_reg`."""
    return [
        f'  call void @dx.op.rawBufferStore.f32(i32 140, %dx.types.Handle {gir_handle}, i32 {idx_reg}, i32 0, float 0.000000e+00, float 0.000000e+00, float 0.000000e+00, float undef, i8 7, i32 4)',
        f'  call void @dx.op.rawBufferStore.i32(i32 140, %dx.types.Handle {gir_handle}, i32 {idx_reg}, i32 12, i32 0, i32 undef, i32 undef, i32 undef, i8 1, i32 4)',
        f'  call void @dx.op.rawBufferStore.i32(i32 140, %dx.types.Handle {gir_handle}, i32 {idx_reg}, i32 16, i32 0, i32 undef, i32 undef, i32 undef, i8 1, i32 4)',
        f'  call void @dx.op.rawBufferStore.f32(i32 140, %dx.types.Handle {gir_handle}, i32 {idx_reg}, i32 20, float 0.000000e+00, float undef, float undef, float undef, i8 1, i32 4)',
        f'  call void @dx.op.rawBufferStore.f32(i32 140, %dx.types.Handle {gir_handle}, i32 {idx_reg}, i32 24, float 0.000000e+00, float 0.000000e+00, float undef, float undef, i8 3, i32 4)',
    ]


def patch_sub2_sky_gir_clear(fn: str, cb_h: str, ret_label: str, shader_hash: str) -> str:
    """On compacted sky anchors (`depth == 0.0`, right after `fov.ts0.done`), clear both active `giReservoirs`
    slices (`s0 = (cb6[197].w != 0) ? (cb6[63].x & 1) : 0`, `s1 = s0 | 2`) across `k = 0..cnt-1` so foreground
    siblings on sky silhouettes never expose stale/uninitialized GI reservoirs to downstream ReSTIR GI passes."""
    m_gir = re.search(
        r'  (%\d+) = load %"class\.RWStructuredBuffer<RTXDI_PackedGIReservoir>", '
        r'%"class\.RWStructuredBuffer<RTXDI_PackedGIReservoir>"\* @"\\01\?giReservoirs@@',
        fn,
    )
    if not m_gir:
        raise ValueError(f'{shader_hash}: missing giReservoirs load for Subfamily 2 sky clear')
    gir_val = m_gir.group(1)

    m_done = re.search(rf'(fov\.ts0\.done:[^\n]*\n)  br label {re.escape(ret_label)}\n', fn)
    if not m_done:
        raise ValueError(f'{shader_hash}: expected fov.ts0.done -> br label {ret_label} on Subfamily 2 sky exit')

    sky_blocks = [
        m_done.group(1).rstrip('\n'),
        f'  br i1 %fov.do_dup, label %fov.sky_gir.pre, label {ret_label}',
        '',
        'fov.sky_gir.pre:',
        f'  %fov.sky.c197 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {cb_h}, i32 197)',
        '  %fov.sky.tflag = extractvalue %dx.types.CBufRet.i32 %fov.sky.c197, 3',
        '  %fov.sky.ten = icmp ne i32 %fov.sky.tflag, 0',
        f'  %fov.sky.c63 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {cb_h}, i32 63)',
        '  %fov.sky.f0 = extractvalue %dx.types.CBufRet.i32 %fov.sky.c63, 0',
        '  %fov.sky.fbit = and i32 %fov.sky.f0, 1',
        '  %fov.sky.s0 = select i1 %fov.sky.ten, i32 %fov.sky.fbit, i32 0',
        '  %fov.sky.s1 = or i32 %fov.sky.s0, 2',
        f'  %fov.sky.c101 = call %dx.types.CBufRet.i32 @dx.op.cbufferLoadLegacy.i32(i32 59, %dx.types.Handle {cb_h}, i32 101)',
        '  %fov.sky.ap = extractvalue %dx.types.CBufRet.i32 %fov.sky.c101, 3',
        '  %fov.sky.rp = extractvalue %dx.types.CBufRet.i32 %fov.sky.c101, 2',
        '  %fov.sky.tx = lshr i32 %fov.px_eff, 4',
        '  %fov.sky.ty = lshr i32 %fov.py_eff, 4',
        '  %fov.sky.lx = and i32 %fov.px_eff, 15',
        '  %fov.sky.ly4 = shl i32 %fov.py_eff, 4',
        '  %fov.sky.lym = and i32 %fov.sky.ly4, 240',
        '  %fov.sky.tx8 = shl i32 %fov.sky.tx, 8',
        '  %fov.sky.to0 = or i32 %fov.sky.tx8, %fov.sky.lx',
        '  %fov.sky.to1 = or i32 %fov.sky.to0, %fov.sky.lym',
        '  %fov.sky.roff = mul i32 %fov.sky.rp, %fov.sky.ty',
        '  %fov.sky.bxy = add i32 %fov.sky.to1, %fov.sky.roff',
        '  %fov.sky.ao0 = mul i32 %fov.sky.ap, %fov.sky.s0',
        '  %fov.sky.ao1 = mul i32 %fov.sky.ap, %fov.sky.s1',
        '  %fov.sky.base0 = add i32 %fov.sky.bxy, %fov.sky.ao0',
        '  %fov.sky.base1 = add i32 %fov.sky.bxy, %fov.sky.ao1',
        f'  %fov.sky.girh = call %dx.types.Handle @"dx.op.createHandleForLib.class.RWStructuredBuffer<RTXDI_PackedGIReservoir>"(i32 160, %"class.RWStructuredBuffer<RTXDI_PackedGIReservoir>" {gir_val})',
        '  %fov.sky.is4 = icmp uge i32 %fov.tier, 3',
        '  %fov.sky.xsh = select i1 %fov.sky.is4, i32 2, i32 1',
        '  %fov.sky.xmsk = select i1 %fov.sky.is4, i32 3, i32 1',
        '  %fov.sky.cnt = shl i32 1, %fov.tier',
        '  br label %fov.sky_gir.loop',
        '',
        'fov.sky_gir.loop:',
        '  %fov.sky.k = phi i32 [ 0, %fov.sky_gir.pre ], [ %fov.sky.kn, %fov.sky_gir.loop ]',
        '  %fov.sky.dx = and i32 %fov.sky.k, %fov.sky.xmsk',
        '  %fov.sky.dy = lshr i32 %fov.sky.k, %fov.sky.xsh',
        '  %fov.sky.dy16 = shl nuw nsw i32 %fov.sky.dy, 4',
        '  %fov.sky.off = or i32 %fov.sky.dy16, %fov.sky.dx',
        '  %fov.sky.idx0 = add i32 %fov.sky.base0, %fov.sky.off',
        '  %fov.sky.idx1 = add i32 %fov.sky.base1, %fov.sky.off',
        *emit_empty_gir_stores('%fov.sky.girh', '%fov.sky.idx0'),
        *emit_empty_gir_stores('%fov.sky.girh', '%fov.sky.idx1'),
        '  %fov.sky.kn = add nuw nsw i32 %fov.sky.k, 1',
        '  %fov.sky.more = icmp ult i32 %fov.sky.kn, %fov.sky.cnt',
        f'  br i1 %fov.sky.more, label %fov.sky_gir.loop, label {ret_label}',
    ]
    return fn[:m_done.start()] + '\n'.join(sky_blocks) + '\n' + fn[m_done.end():]


def assert_sfi0_unchanged(orig: bytes, rebuilt: bytes, shader_hash: str) -> None:
    """Confirm the SFI0 shader feature flags chunk did not change during LLVM reassembly."""
    old = {f: bytes(orig[s - 8:s + n]) for f, s, n in dc.parts(orig)}
    new = {f: bytes(rebuilt[s - 8:s + n]) for f, s, n in dc.parts(rebuilt)}
    if old.get(b'SFI0') != new.get(b'SFI0'):
        raise RuntimeError(f'{shader_hash}: SFI0 feature flags chunk changed during reassembly')


def patch_rgs_reference_main(ir: str, shader_hash: str) -> tuple[str, dict]:
    """Patch one non-SHARC-update rgs_reference_main DXR library with Levers 1, 2, 3a, 3b."""
    ir = frt.grow_cb6_3300_to_3328(ir, 'gCommonConstants')
    if shader_hash in SUBFAMILY2_HASHES or shader_hash in LSHR1_GIRN_HASHES:
        ir = ensure_dispatch_rays_dims_decl(ir)
    start, end = extract_rgs_span(ir)
    fn = ir[start:end]

    # Locate bb %0 handle, dispatchRaysIndex, tile X offset, lshr1 (if present).
    m0 = re.search(r'define void [^\n]*\{.*?(?=\n; <label>:)', fn, re.S)
    if not m0:
        raise ValueError(f'{shader_hash}: missing bb %0')
    bb0 = m0.group(0)

    m_cb = re.search(r'  (%\d+) = call %dx\.types\.Handle @dx\.op\.createHandleForLib\.gCommonConstants\(', bb0)
    m_dx = re.search(r'  (%\d+) = call i32 @dx\.op\.dispatchRaysIndex\.i32\(i32 145, i8 0\)', bb0)
    m_dy = re.search(r'  (%\d+) = call i32 @dx\.op\.dispatchRaysIndex\.i32\(i32 145, i8 1\)', bb0)
    if not (m_cb and m_dx and m_dy):
        raise ValueError(f'{shader_hash}: missing cb6 handle or dispatchRaysIndex in bb %0')
    cb_h, dx_reg, py_reg = m_cb.group(1), m_dx.group(1), m_dy.group(1)

    m_xraw = re.search(
        rf'  (%\d+) = add i32 (%\d+), {re.escape(dx_reg)}\n',
        bb0,
    )
    if not m_xraw:
        raise ValueError(f'{shader_hash}: missing x_raw = tileOff + dx in bb %0')
    x_raw = m_xraw.group(1)
    tile_off_reg = m_xraw.group(2)

    m_lshr = re.search(rf'  (%\d+) = lshr i32 {re.escape(x_raw)}, 1\n', bb0)
    px_reg = m_lshr.group(1) if m_lshr else x_raw
    anchor_line = m_lshr.group(0) if m_lshr else m_xraw.group(0)
    is_lshr1_girn = shader_hash in LSHR1_GIRN_HASHES
    is_sub2 = shader_hash in SUBFAMILY2_HASHES
    if is_lshr1_girn and not m_lshr:
        raise ValueError(f'{shader_hash}: expected lshr1 in Subfamily 1a')
    if is_sub2 and m_lshr:
        raise ValueError(f'{shader_hash}: unexpected lshr1 in Subfamily 2')

    # Locate the unique `ret void` block label in rgs_reference_main (for whole-warp exit).
    m_ret = re.search(r'; <label>:(\d+)[^\n]*\n  ret void\n\}$', fn)
    if not m_ret:
        raise ValueError(f'{shader_hash}: expected single tail ret void block')
    ret_label = f'%{m_ret.group(1)}'

    # Verify no phi references %0 and no early uses of px_reg/py_reg before anchor_line if we split/remap.
    if is_lshr1_girn or is_sub2:
        if re.search(r'phi .*?, %0 \]', fn):
            raise ValueError(f'{shader_hash}: unexpected phi referencing %0 before split')
        pre_anchor = bb0[m_dy.end():bb0.index(anchor_line) + len(anchor_line)]
        if re.search(rf'{re.escape(py_reg)}(?!\d)', pre_anchor):
            raise ValueError(f'{shader_hash}: unexpected use of {py_reg} before anchor_line')

    block_shift = 4 if is_sub2 else 3
    eval_lines = [
        f'  %fov.c58 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle {cb_h}, i32 58)',
        '  %fov.inv_w = extractvalue %dx.types.CBufRet.f32 %fov.c58, 2',
        '  %fov.inv_h = extractvalue %dx.types.CBufRet.f32 %fov.c58, 3',
        frt.emit_cb207_eval(cb_h, px_reg, py_reg, '%fov.inv_w', '%fov.inv_h', block_shift=block_shift),
        # Shared ring masks
        '  %fov.m1_mid = and i1 %fov.m1, %fov.mid',
        '  %fov.m1_out = and i1 %fov.m1, %fov.out',
        '  %fov.m2_mid = and i1 %fov.m2, %fov.mid',
        '  %fov.m2_out = and i1 %fov.m2, %fov.out',
        # Lever 1 control (for 1a & 3): Mode 1 outer, Mode 2 mid+outer.
        '  %fov.drop2spp_raw = or i1 %fov.m1_out, %fov.m2_mid',
    ]

    if is_lshr1_girn:
        eval_lines.extend([
            '  %fov.hf = extractvalue %dx.types.CBufRet.f32 %fov.c58, 1',
            '  %fov.hi = fptoui float %fov.hf to i32',
            '  %fov.h8 = and i32 %fov.hi, -8',
            f'  %fov.in_h8 = icmp ult i32 {py_reg}, %fov.h8',
            '  %fov.dx_dim = call i32 @dx.op.dispatchRaysDimensions.i32(i32 146, i8 0)',
            '  %fov.dy_dim = call i32 @dx.op.dispatchRaysDimensions.i32(i32 146, i8 1)',
            '  %fov.dx_dim2 = and i32 %fov.dx_dim, -2',
            '  %fov.dy_dim8 = and i32 %fov.dy_dim, -8',
            f'  %fov.in_dx2 = icmp ult i32 {dx_reg}, %fov.dx_dim2',
            f'  %fov.in_dy8 = icmp ult i32 {py_reg}, %fov.dy_dim8',
            f'  %fov.toff1 = and i32 {tile_off_reg}, 1',
            '  %fov.toff2_ok = icmp eq i32 %fov.toff1, 0',
            '  %fov.in_dim = and i1 %fov.in_dx2, %fov.in_dy8',
            '  %fov.in_h8_d = and i1 %fov.in_h8, %fov.in_dim',
            '  %fov.in_1a = and i1 %fov.in_h8_d, %fov.toff2_ok',
            '  %fov.drop2spp = and i1 %fov.drop2spp_raw, %fov.in_1a',
            '  %fov.keep2spp = xor i1 %fov.drop2spp, true',
        ])
    else:
        eval_lines.extend([
            '  %fov.drop2spp = and i1 %fov.drop2spp_raw, true',
            '  %fov.keep2spp = xor i1 %fov.drop2spp, true',
        ])

    eval_lines.extend([
        # Lever 2 control (Bounce-1+ RR): Mode 1 mid=0.667/1.5, out=0.50/2.0; Mode 2 mid=0.50/2.0, out=0.333/3.0.
        '  %fov.rr_a0 = or i1 %fov.m1_mid, %fov.m1_out',
        '  %fov.rr_a1 = or i1 %fov.m2_mid, %fov.m2_out',
        '  %fov.rr_active = or i1 %fov.rr_a0, %fov.rr_a1',
        f'  %fov.rr_p1 = select i1 %fov.m1_mid, float {flt(2.0 / 3.0)}, float {flt(1.0)}',
        f'  %fov.rr_p2 = select i1 %fov.m1_out, float {flt(0.50)}, float %fov.rr_p1',
        f'  %fov.rr_p3 = select i1 %fov.m2_mid, float {flt(0.50)}, float %fov.rr_p2',
        f'  %fov.rr_p = select i1 %fov.m2_out, float {flt(1.0 / 3.0)}, float %fov.rr_p3',
        f'  %fov.rr_inv1 = select i1 %fov.m1_mid, float {flt(1.5)}, float {flt(1.0)}',
        f'  %fov.rr_inv2 = select i1 %fov.m1_out, float {flt(2.0)}, float %fov.rr_inv1',
        f'  %fov.rr_inv3 = select i1 %fov.m2_mid, float {flt(2.0)}, float %fov.rr_inv2',
        f'  %fov.rr_inv = select i1 %fov.m2_out, float {flt(3.0)}, float %fov.rr_inv3',
        # Lever 3a control (SHARC early-out): Mode 1 mid=0.5x dist, out=force; Mode 2 mid=0.25x dist, out=force.
        f'  %fov.sh_d1 = select i1 %fov.m1_mid, float {flt(0.5)}, float {flt(1.0)}',
        f'  %fov.sh_dscale = select i1 %fov.m2_mid, float {flt(0.25)}, float %fov.sh_d1',
        '  %fov.sh_force = or i1 %fov.m1_out, %fov.m2_out',
        # Lever 3b control (ReGIR RIS candidate cap cb6[194].z): Mode 1 mid=4, out=2; Mode 2 mid=2, out=1.
        '  %fov.rg_c1 = select i1 %fov.m1_mid, i32 4, i32 -1',
        '  %fov.rg_c2 = select i1 %fov.m1_out, i32 2, i32 %fov.rg_c1',
        '  %fov.rg_c3 = select i1 %fov.m2_mid, i32 2, i32 %fov.rg_c2',
        '  %fov.regir_cap = select i1 %fov.m2_out, i32 1, i32 %fov.rg_c3',
    ])

    py_remaps = 0
    px_remaps = 0
    sub2_ts_dups = 0
    sub2_gir_dups = 0

    if is_sub2:
        # Subfamily 2 (unified 3-ring whole-warp compaction: 1x1 / 2x1 / 2x2 / 8x4-aligned 4x2 / 32x16-aligned 4x4):
        #   Mode 1 (Balanced): outer = 2x1
        #   Mode 2 (High):     mid = 2x1, outer = 2x2, far (cb6[207].w pt_far_mode) = 2x2 / 4x2 / 4x4
        eval_lines.extend([
            '  %fov.wf = extractvalue %dx.types.CBufRet.f32 %fov.c58, 0',
            '  %fov.hf = extractvalue %dx.types.CBufRet.f32 %fov.c58, 1',
            '  %fov.wi = fptoui float %fov.wf to i32',
            '  %fov.hi = fptoui float %fov.hf to i32',
            '  %fov.w16 = and i32 %fov.wi, -16',
            '  %fov.h16 = and i32 %fov.hi, -16',
            f'  %fov.in_w16 = icmp ult i32 {px_reg}, %fov.w16',
            f'  %fov.in_h16 = icmp ult i32 {py_reg}, %fov.h16',
            '  %fov.in_16 = and i1 %fov.in_w16, %fov.in_h16',
        ])
        comp = emit_3ring_dxr_compaction(
            px_reg=px_reg,
            py_reg=py_reg,
            wi_reg='%fov.wi',
            can_reg='%fov.in_16',
            far_shift=16,
            ret_label=ret_label,
            dx_reg=dx_reg,
            tile_off_reg=tile_off_reg,
        )
        split_end_line = comp[-1]
        eval_lines.extend(comp)
    elif is_lshr1_girn:
        split_end_line = f'  %fov.py_eff = select i1 %fov.drop2spp, i32 %fov.py_shift, i32 {py_reg}'
        eval_lines.extend([
            f'  %fov.y4 = and i32 {py_reg}, 4',
            '  %fov.is_bot4 = icmp ne i32 %fov.y4, 0',
            '  %fov.skip_warp = and i1 %fov.is_bot4, %fov.drop2spp',
            f'  br i1 %fov.skip_warp, label {ret_label}, label %fov.bb0_cont',
            '',
            'fov.bb0_cont:',
            f'  %fov.odd_bit = and i32 {x_raw}, 1',
            '  %fov.y_add = shl nuw nsw i32 %fov.odd_bit, 2',
            f'  %fov.py_shift = add i32 {py_reg}, %fov.y_add',
            split_end_line,
        ])

    fn = frt.replace_exact(fn, anchor_line, anchor_line + '\n'.join(eval_lines) + '\n')

    # Rewrite downstream pixel coordinate uses after fov.bb0_cont.
    if is_sub2:
        split_tok = split_end_line + '\n'
        split_pos = fn.index(split_tok) + len(split_tok)
        head, tail = fn[:split_pos], fn[split_pos:]
        tail, px_remaps = re.subn(rf'{re.escape(px_reg)}(?!\d)', '%fov.px_eff', tail)
        tail, py_remaps = re.subn(rf'{re.escape(py_reg)}(?!\d)', '%fov.py_eff', tail)
        if px_remaps < 15 or py_remaps < 15:
            raise ValueError(f'{shader_hash}: expected >= 15 px/py uses, got px={px_remaps} py={py_remaps}')
        fn = head + tail
        # Duplicate all textureStore & giReservoirs stores across 2x1 / 2x2 / 4x2 / 4x4 quads!
        fn, sub2_ts_dups = duplicate_sub2_texture_stores(fn, shader_hash)
        fn, sub2_gir_dups = duplicate_sub2_gir_stores(fn, shader_hash)
        # Clear both active giReservoirs slices on compacted sky early-exits so silhouette siblings never read stale GI.
        fn = patch_sub2_sky_gir_clear(fn, cb_h, ret_label, shader_hash)
        # Audit: confirm zero unduplicated textureStore calls remain inside rgs_reference_main.
        total_ts = len(re.findall(r'dx\.op\.textureStore\.(?:f32|i32)\(', fn))
        if total_ts != sub2_ts_dups * 2:
            raise ValueError(
                f'{shader_hash}: Subfamily 2 store audit mismatch ts={total_ts} (expected {sub2_ts_dups * 2})'
            )
    elif is_lshr1_girn:
        split_tok = split_end_line + '\n'
        split_pos = fn.index(split_tok) + len(split_tok)
        head, tail = fn[:split_pos], fn[split_pos:]
        tail, py_remaps = re.subn(rf'{re.escape(py_reg)}(?!\d)', '%fov.py_eff', tail)
        if py_remaps < 15:
            raise ValueError(f'{shader_hash}: expected >= 15 downstream uses of {py_reg}, got {py_remaps}')
        fn = head + tail

    stats = {
        'sub2_2x': is_sub2,
        'px_remaps': px_remaps,
        'py_remaps': py_remaps,
        'ts_dups': sub2_ts_dups,
        'gir_dups': sub2_gir_dups,
        'lshr1_2spp': False,
        'dyn_spp_reads': 0,
        'rr_bounce': False,
        'sharc': False,
        'regir_caps': 0,
    }

    # --- Lever 1b: Subfamily 1a (6 lshr1, GIR=N) ---
    if is_lshr1_girn:
        m_ls = re.search(
            r'(  (%\d+) = icmp eq i32 %\d+, 0\n)'
            r'  br i1 \2, label (%\d+), label (%\d+)\n\n'
            r'; <label>:(\d+)[^\n]*\n'
            rf'  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle {re.escape(cb_h)}, i32 78\)',
            fn,
        )
        if not m_ls or f'%{m_ls.group(5)}' != m_ls.group(3):
            raise ValueError(f'{shader_hash}: missing Subfamily 1a lobe-split anchor')
        old_br = f'{m_ls.group(1)}  br i1 {m_ls.group(2)}, label {m_ls.group(3)}, label {m_ls.group(4)}\n'
        new_br = (
            f'{m_ls.group(1)}'
            f'  %fov.go_lobe_split = and i1 {m_ls.group(2)}, %fov.keep2spp\n'
            f'  br i1 %fov.go_lobe_split, label {m_ls.group(3)}, label {m_ls.group(4)}\n'
        )
        fn = frt.replace_exact(fn, old_br, new_br)

        m_ht = re.search(
            rf'  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle {re.escape(cb_h)}, i32 78\)[^\n]*\n'
            r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \1, 0\n'
            r'  (%\d+) = icmp ne i32 \2, 0\n'
            r'(  %\d+ = fmul fast float %\d+, 5\.000000e-01\n'
            r'  %\d+ = fmul fast float %\d+, 5\.000000e-01\n)',
            fn,
        )
        if not m_ht:
            raise ValueError(f'{shader_hash}: missing Subfamily 1a hitT*0.5 anchor')
        old_ht = m_ht.group(0)
        flag_reg = m_ht.group(3)
        new_ht = old_ht.replace(
            f'  {flag_reg} = icmp ne i32 {m_ht.group(2)}, 0\n',
            f'  %fov.ht_raw = icmp ne i32 {m_ht.group(2)}, 0\n'
            f'  {flag_reg} = and i1 %fov.ht_raw, %fov.keep2spp\n',
        )
        fn = frt.replace_exact(fn, old_ht, new_ht)
        stats['lshr1_2spp'] = True

    # --- Lever 1c: Subfamily 3 (12 dynamic-SPP cb6[188].y shaders) ---
    spp_loads = list(re.finditer(
        rf'  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle {re.escape(cb_h)}, i32 188\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \1, 1\n',
        fn,
    ))
    if spp_loads:
        if len(spp_loads) != 8:
            raise ValueError(f'{shader_hash}: expected 8 cb6[188].y reads in Subfamily 3, got {len(spp_loads)}')
        for idx, m_spp in enumerate(spp_loads):
            reg = m_spp.group(2)
            old_line = f'  {reg} = extractvalue %dx.types.CBufRet.i32 {m_spp.group(1)}, 1\n'
            new_lines = (
                f'  %fov.spp_raw.{idx} = extractvalue %dx.types.CBufRet.i32 {m_spp.group(1)}, 1\n'
                f'  %fov.spp_gt1.{idx} = icmp ugt i32 %fov.spp_raw.{idx}, 1\n'
                f'  %fov.spp_cap.{idx} = and i1 %fov.spp_gt1.{idx}, %fov.drop2spp\n'
                f'  {reg} = select i1 %fov.spp_cap.{idx}, i32 1, i32 %fov.spp_raw.{idx}\n'
            )
            fn = frt.replace_exact(fn, old_line, new_lines)
        m_dls = re.search(
            r'(  (%\d+) = icmp eq i32 %\d+, 0\n'
            r'  br i1 \2, label (%\d+), label (%\d+)\n\n'
            r'; <label>:(\d+)[^\n]*\n'
            rf'  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle {re.escape(cb_h)}, i32 78\)[^\n]*\n'
            r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \6, 0\n)'
            r'  (%\d+) = icmp eq i32 \7, 0\n',
            fn,
        )
        if not m_dls or f'%{m_dls.group(5)}' != m_dls.group(3):
            raise ValueError(f'{shader_hash}: missing Subfamily 3 cb6[78].0 lobe-split anchor')
        eq_reg = m_dls.group(8)
        old_dls = m_dls.group(0)
        new_dls = old_dls.replace(
            f'  {eq_reg} = icmp eq i32 {m_dls.group(7)}, 0\n',
            f'  %fov.det_split = icmp eq i32 {m_dls.group(7)}, 0\n'
            f'  {eq_reg} = and i1 %fov.det_split, %fov.keep2spp\n',
        )
        fn = frt.replace_exact(fn, old_dls, new_dls)
        stats['dyn_spp_reads'] = len(spp_loads)

    # --- Lever 2: Unbiased Bounce-1+ Russian Roulette (30/30) ---
    m_loop = re.search(
        r'(  %\d+ = add nsw i32 %\d+, 1\n'
        r'(?:  [^\n]*\n){0,4})'
        r'  br i1 (%\d+), label (%\d+), label (%\d+), !llvm\.loop !(\d+)\n',
        fn,
    )
    if not m_loop:
        raise ValueError(f'{shader_hash}: missing inner bounce !llvm.loop backedge')
    cont_reg, hdr_label, exit_label, loop_md = (
        m_loop.group(2), m_loop.group(3), m_loop.group(4), m_loop.group(5)
    )
    hdr_num = hdr_label[1:]
    latch_label = enclosing_block_label(fn, m_loop.start())

    m_hdr = re.search(rf'(?m)^; <label>:{hdr_num}[^\n]*\n(.*?)(?=\n; <label>:|\n\}})', fn, re.S)
    if not m_hdr:
        raise ValueError(f'{shader_hash}: missing loop header block {hdr_label}')
    hdr_body = m_hdr.group(1)

    tp_phis = list(re.finditer(
        rf'  (%\d+) = phi half \[ 0xH3C00, (%\d+) \], \[ (%\d+), {re.escape(latch_label)} \]',
        hdr_body,
    ))
    tp_pre_idx, tp_in_idx = 2, 3
    if len(tp_phis) != 3:
        tp_phis = list(re.finditer(
            rf'  (%\d+) = phi half \[ (%\d+), {re.escape(latch_label)} \], \[ 0xH3C00, (%\d+) \]',
            hdr_body,
        ))
        tp_pre_idx, tp_in_idx = 3, 2
    if len(tp_phis) != 3:
        raise ValueError(f'{shader_hash}: expected 3 throughput phi half [0xH3C00] in {hdr_label}, got {len(tp_phis)}')
    pre_label = tp_phis[0].group(tp_pre_idx)

    rng_latch = None
    for m_iphi in re.finditer(
        rf'  (%\d+) = phi i32 \[ ([^,]+), (%\d+) \], \[ ([^,]+), (%\d+) \]',
        hdr_body,
    ):
        phi_reg = m_iphi.group(1)
        if re.search(rf'mul i32 {re.escape(phi_reg)}, 1664525\b', fn):
            if m_iphi.group(5) == latch_label:
                rng_latch = m_iphi.group(4)
            elif m_iphi.group(3) == latch_label:
                rng_latch = m_iphi.group(2)
            break
    if not rng_latch or not rng_latch.startswith('%'):
        raise ValueError(f'{shader_hash}: could not locate loop RNG phi/latch reg in {hdr_label}')

    # Fire Lever 2 RR at most once per ray (bounce 0 -> 1) via a loop-carried i1 phi so >2-bounce modes
    # (Photo Mode / dynamic cb6[188].z > 2) or glass transmission bounces never compound inv_p^b (9x..27x).
    inv_2p24 = flt(1.0 / 16777216.0)
    fp16_max = flt(65504.0)
    rr_lines = [
        '  %fov.rr.not_used = xor i1 %fov.rr.used, true',
        '  %fov.rr.run = and i1 %fov.rr_active, %fov.rr.not_used',
        f'  %fov.rr.h0 = lshr i32 {rng_latch}, 16',
        f'  %fov.rr.h1 = xor i32 {rng_latch}, %fov.rr.h0',
        '  %fov.rr.h2 = mul i32 %fov.rr.h1, 73244475',
        '  %fov.rr.h3 = lshr i32 %fov.rr.h2, 16',
        '  %fov.rr.h4 = xor i32 %fov.rr.h2, %fov.rr.h3',
        '  %fov.rr.u24 = lshr i32 %fov.rr.h4, 8',
        '  %fov.rr.uf = uitofp i32 %fov.rr.u24 to float',
        f'  %fov.rr.u = fmul fast float %fov.rr.uf, {inv_2p24}',
        '  %fov.rr.pass = fcmp fast olt float %fov.rr.u, %fov.rr_p',
        '  %fov.rr.keep = select i1 %fov.rr.run, i1 %fov.rr.pass, i1 true',
        f'  %fov.rr.cont = and i1 {cont_reg}, %fov.rr.keep',
    ]
    new_tp_regs = []
    for k, m_tp in enumerate(tp_phis):
        tp_in = m_tp.group(tp_in_idx)
        out_reg = f'%fov.rr.tp{k}'
        new_tp_regs.append((m_tp.group(0), tp_in, out_reg))
        rr_lines.extend([
            f'  %fov.rr.f{k} = fpext half {tp_in} to float',
            f'  %fov.rr.s{k} = fmul fast float %fov.rr.f{k}, %fov.rr_inv',
            f'  %fov.rr.ov{k} = fcmp fast ogt float %fov.rr.s{k}, {fp16_max}',
            f'  %fov.rr.cl{k} = select i1 %fov.rr.ov{k}, float {fp16_max}, float %fov.rr.s{k}',
            f'  %fov.rr.h{k}_s = fptrunc float %fov.rr.cl{k} to half',
            f'  {out_reg} = select i1 %fov.rr.run, half %fov.rr.h{k}_s, half {tp_in}',
        ])
    old_backedge = f'  br i1 {cont_reg}, label {hdr_label}, label {exit_label}, !llvm.loop !{loop_md}\n'
    new_backedge = (
        '\n'.join(rr_lines) + '\n'
        + f'  br i1 %fov.rr.cont, label {hdr_label}, label {exit_label}, !llvm.loop !{loop_md}\n'
    )
    fn = frt.replace_exact(fn, old_backedge, new_backedge)

    used_phi = f'  %fov.rr.used = phi i1 [ false, {pre_label} ], [ true, {latch_label} ]'
    for idx_phi, (orig_phi, tp_in, out_reg) in enumerate(new_tp_regs):
        updated_phi = orig_phi.replace(f'[ {tp_in}, {latch_label} ]', f'[ {out_reg}, {latch_label} ]')
        if idx_phi == 0:
            updated_phi = used_phi + '\n' + updated_phi
        fn = frt.replace_exact(fn, orig_phi, updated_phi)
    stats['rr_bounce'] = True

    # --- Lever 3a: SHARC Radiance Cache Early Termination (15/15 SHARC=QUERY) ---
    m_sharc = re.search(
        r'(  %\d+ = fmul fast float %\d+, 0x3E88000000000000\n'
        r'  %\d+ = fadd fast float %\d+, 1\.000000e\+00\n)'
        r'  (%\d+) = fmul fast float (%\d+), (%\d+)\n'
        r'  (%\d+) = fcmp fast ogt float (%\d+), \2\n'
        r'(  %\d+ = or i32 %\d+, %\d+\n'
        r'  (%\d+) = icmp ne i32 %\d+, 0\n)'
        r'  (%\d+) = and i1 \8, \5\n',
        fn,
    )
    if m_sharc:
        thresh_reg, vox_reg, jitter_reg = m_sharc.group(2), m_sharc.group(3), m_sharc.group(4)
        dist_ok_reg, hit_t_reg = m_sharc.group(5), m_sharc.group(6)
        diff_any_reg, elig_reg = m_sharc.group(8), m_sharc.group(9)
        old_sharc = m_sharc.group(0)
        new_sharc = (
            f'{m_sharc.group(1)}'
            f'  %fov.sh_t0 = fmul fast float {vox_reg}, {jitter_reg}\n'
            f'  {thresh_reg} = fmul fast float %fov.sh_t0, %fov.sh_dscale\n'
            f'  {dist_ok_reg} = fcmp fast ogt float {hit_t_reg}, {thresh_reg}\n'
            f'{m_sharc.group(7)}'
            f'  %fov.sh_dist = or i1 {dist_ok_reg}, %fov.sh_force\n'
            f'  {elig_reg} = and i1 {diff_any_reg}, %fov.sh_dist\n'
        )
        fn = frt.replace_exact(fn, old_sharc, new_sharc)
        stats['sharc'] = True

    # --- Lever 3b: Unbiased ReGIR RIS Candidate Cap cb6[194].z (30/30) ---
    regir_loads = list(re.finditer(
        rf'  (%\d+) = call %dx\.types\.CBufRet\.i32 @dx\.op\.cbufferLoadLegacy\.i32\(i32 59, %dx\.types\.Handle {re.escape(cb_h)}, i32 194\)[^\n]*\n'
        r'  (%\d+) = extractvalue %dx\.types\.CBufRet\.i32 \1, 2\n',
        fn,
    ))
    if len(regir_loads) != 3:
        raise ValueError(f'{shader_hash}: expected 3 cb6[194].z reads, got {len(regir_loads)}')
    for idx in (1, 2):
        m_rg = regir_loads[idx]
        reg = m_rg.group(2)
        old_line = f'  {reg} = extractvalue %dx.types.CBufRet.i32 {m_rg.group(1)}, 2\n'
        new_lines = (
            f'  %fov.rg_raw.{idx} = extractvalue %dx.types.CBufRet.i32 {m_rg.group(1)}, 2\n'
            f'  %fov.rg_lt.{idx} = icmp ult i32 %fov.rg_raw.{idx}, %fov.regir_cap\n'
            f'  {reg} = select i1 %fov.rg_lt.{idx}, i32 %fov.rg_raw.{idx}, i32 %fov.regir_cap\n'
        )
        fn = frt.replace_exact(fn, old_line, new_lines)
        stats['regir_caps'] += 1

    return ir[:start] + fn + ir[end:], stats


def main() -> int:
    verify_dxr_remaps()
    ap = argparse.ArgumentParser(description='Generate foveated Path Tracing DXR RayGen twins.')
    ap.add_argument('--cache', type=Path, default=DEFAULT_CACHE, help='Cyberpunk 2077 2.51 staticshader_final.cache')
    ap.add_argument('--src-dir', type=Path, default=None, help='Optional directory of raw Patch 2.51 <hash>.dxil originals')
    ap.add_argument('--base-dir', type=Path, default=None, help='Optional override: pre-stereo-patched stereo_rt bases (must have 3300 B cb6)')
    ap.add_argument('--base-ref', default=None, help='Optional override: git ref holding pre-stereo-patched 3300 B stereo_rt bases')
    ap.add_argument('--out', type=Path, default=ROOT / 'src' / 'Shaders' / 'stereo_rt')
    ap.add_argument('--hashes', nargs='*', default=PT_RAYGEN_HASHES)
    ap.add_argument('--dry-run', action='store_true')
    args = ap.parse_args()

    for h in args.hashes:
        if h in SHARC_UPDATE_HASHES:
            raise ValueError(f'Refusing to degrade SHARC=UPDATE shader {h}')

    use_prepatched = args.base_dir is not None or args.base_ref is not None
    raw_blobs: dict[str, bytes] = {}
    if not use_prepatched:
        raw_blobs = load_raw_sources(args.hashes, cache_path=args.cache, src_dir=args.src_dir)

    if not args.dry_run:
        args.out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='fov_pt_') as td:
        work = Path(td)
        summary = {'sub2_2x': 0, 'lshr1_2spp': 0, 'dyn_spp': 0, 'rr': 0, 'sharc': 0, 'regir': 0}

        for h in args.hashes:
            if args.base_dir is not None:
                raw = (args.base_dir / f'{h}.dxil').read_bytes()
                ir = ham.disassemble(raw, work)
            elif args.base_ref is not None:
                raw = load_git_blob(args.base_ref, f'src/Shaders/stereo_rt/{h}.dxil')
                ir = ham.disassemble(raw, work)
            else:
                raw = raw_blobs[h]
                ir = ham.disassemble(raw, work)
                ir, _fog = srt.fog_origin(srt.eye_origin(ir, 1.0, True))
            patched_ir, st = patch_rgs_reference_main(ir, h)
            rebuilt = ham.assemble(patched_ir, work)
            assert_sfi0_unchanged(raw, rebuilt, h)
            out_blob = srt.replace_dxil(raw, rebuilt)
            if dc.dxil_hash(out_blob) != out_blob[4:20]:
                raise RuntimeError(f'DXIL container hash mismatch for {h}')
            if not args.dry_run:
                (args.out / f'{h}.dxil').write_bytes(out_blob)
            summary['sub2_2x'] += int(st['sub2_2x'])
            summary['lshr1_2spp'] += int(st['lshr1_2spp'])
            summary['dyn_spp'] += int(st['dyn_spp_reads'] == 8)
            summary['rr'] += int(st['rr_bounce'])
            summary['sharc'] += int(st['sharc'])
            summary['regir'] += int(st['regir_caps'] == 2)
            print(
                f'OK PT  {h}: {len(raw):6d} -> {len(out_blob):6d} B '
                f'(sub2={int(st["sub2_2x"])} ts={st["ts_dups"]} gir={st["gir_dups"]} '
                f'lshr1={int(st["lshr1_2spp"])} px={st["px_remaps"]:2d} py={st["py_remaps"]:2d} '
                f'dyn={st["dyn_spp_reads"]} rr={int(st["rr_bounce"])} sharc={int(st["sharc"])} regir={st["regir_caps"]})'
            )

        print(f'PT RayGen summary ({len(args.hashes)}/{len(PT_RAYGEN_HASHES)}): {summary}')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
