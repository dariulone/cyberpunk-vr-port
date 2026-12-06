"""Center and collimate-align 7 Cyberpunk 2077 scope reticles and repack cyberpunkvrport.archive.

Fixes (all mathematically verified against sight_reflex_vs.hlsl + sight_reflex_ps.hlsl):
  1. Kanetsugu (`Items.w_att_scope_short_07`): `DOT` sat at Y=+32 (+0.541 deg -> +9.4 cm HIGH @ 10m).
     Re-centers `DOT` (tr.Y 32->0) and shifts the companion sight elements up by 30 px.
  2. Add-Vantage / "Прицел+" (`Items.w_att_scope_short_03`): `generic_scope_01_rear.inkwidget` had
     `g9.margin.top=10`, `main_.margin.top=15`, `dot.margin.left=1.38/1.54` (+4.6 cm HIGH @ 10m).
     (Paired with +9.80 mm Z `pos_scope` correction in `rust/crates/cvr-ffi/src/mechanics/optics.rs`.)
  3. SO-21 Saika (`Items.w_att_scope_long_04`): `indicator_rear.mesh` used half-UV `v in [0, 0.5]` and
     `indicator_front.mesh` used `v in [0.5, 1.0]`, putting the aim dot at `v=0.749` (outside
     `SIGHT_DOT_RADIUS=0.12`, erasing collimation and understating `sizeV` by 2x).
     Remaps both meshes to full `v in [0, 1]` and re-centers `scope_long_04_01_back/front.inkwidget`
     onto `(256, 256)` (`v = 0.500`), scaling `tests1.scale.Y` to `1.0` to preserve physical 1:1 shape.
  4. Kairo SA-1 (`Items.w_att_scope_long_06`, EP1): `scope_06_back/front.inkwidget` had non-square
     `600x400` root canvas (aim dot at `v=0.333`, outside `SIGHT_DOT_RADIUS=0.12` -> uncollimated)
     and `dot1.anchorPoint=(0.5, 0)`. Resizes root to `600x600`, fixes `dot1.anchorPoint=(0.5, 0.5)`,
     and shifts TopLeft-anchored children by +100 px Y.
  5. OS-1 GimletEye (`Items.w_att_scope_short_01`): `scope_short_01_01_back.inkwidget` `main_.margin.top=15->0`,
     zeros `dot.margin.left`.
  6. CQO Kanone MINI (`Items.w_att_scope_short_04`): `scope_short_04_01_back.inkwidget` `main_.margin.top=15->0`,
     zeros `dot*.margin.left`.
  7. Handyman / "Умелец" (`Items.w_att_scope_short_06`, Path::Camera): `a77.inkwidget` had
     `centerDot/hairH/hairV/reload/borderBoxTransp/glow` at `tr.Y=-8` (~5.2 cm LOW @ 10m). Re-centers to `tr.Y=0`.
"""
import base64
import hashlib
import json
import shutil
import struct
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CLI = Path.home() / '.dotnet/tools/cp77tools.exe'
GAME = Path(r'C:\Program Files (x86)\Steam\steamapps\common\Cyberpunk 2077')
GAME_ARCH = GAME / 'archive/pc'
VR_ARCHIVE = ROOT / 'mods/archive/cyberpunkvrport.archive'
DEPLOY_ARCHIVE = GAME / 'cyberpunkvrport/archive/cyberpunkvrport.archive'
SOURCE_RAW = ROOT / 'mods/archive/source/raw'
WORK = ROOT / 'build/scope-reticle-fix'

DEPOT_FILES = {
    'kanetsugu.inkwidget': r'base\gameplay\gui\widgets\crosshair\scopes\kanetsugu\kanetsugu.inkwidget',
    'generic_scope_01_rear.inkwidget': r'base\gameplay\gui\widgets\crosshair\scopes\generic_scope_01_rear.inkwidget',
    'scope_long_04_01_back.inkwidget': r'base\gameplay\gui\widgets\crosshair\scopes\scope_long_04_01_back.inkwidget',
    'scope_long_04_01_front.inkwidget': r'base\gameplay\gui\widgets\crosshair\scopes\scope_long_04_01_front.inkwidget',
    'w_att__scope_long_04_01_indicator_rear.mesh': r'base\weapons\firearms\attachments\scope\w_att__scope_long_04\entities\meshes\w_att__scope_long_04_01_indicator_rear.mesh',
    'w_att__scope_long_04_01_indicator_front.mesh': r'base\weapons\firearms\attachments\scope\w_att__scope_long_04\entities\meshes\w_att__scope_long_04_01_indicator_front.mesh',
    'scope_06_back.inkwidget': r'ep1\gameplay\gui\widgets\crosshairs\scopes\scope_06\scope_06_back.inkwidget',
    'scope_06_front.inkwidget': r'ep1\gameplay\gui\widgets\crosshairs\scopes\scope_06\scope_06_front.inkwidget',
    'scope_short_01_01_back.inkwidget': r'base\gameplay\gui\widgets\crosshair\scopes\scope_short_01_01_back.inkwidget',
    'scope_short_04_01_back.inkwidget': r'base\gameplay\gui\widgets\crosshair\scopes\scope_short_04_01_back.inkwidget',
    'a77.inkwidget': r'base\gameplay\gui\widgets\crosshair\scopes\a77\a77.inkwidget',
    'osprey.inkwidget': r'ep1\gameplay\gui\widgets\crosshairs\scopes\osprey\osprey.inkwidget',
}


def run_cli(*args):
    r = subprocess.run([str(CLI), *[str(a) for a in args]], capture_output=True, text=True)
    if r.returncode != 0:
        print('CLI FAILED:', args)
        print(r.stdout[-2500:])
        print(r.stderr[-2500:])
        raise SystemExit(1)
    return r.stdout


def walk_widgets(doc):
    """Yield every widget dict (with `$type` starting with `ink` and a `name`) across all libraryItems."""
    def _walk(obj):
        if isinstance(obj, dict):
            t = obj.get('$type', '')
            if isinstance(t, str) and t.startswith('ink') and 'name' in obj and 'layout' in obj:
                yield obj
            for v in obj.values():
                yield from _walk(v)
        elif isinstance(obj, list):
            for v in obj:
                yield from _walk(v)
    yield from _walk(doc['Data']['RootChunk']['libraryItems'])


def direct_children(widget, handles):
    ch = widget.get('children')
    if not isinstance(ch, dict):
        return []
    cd = ch.get('Data') or handles.get(ch.get('HandleRefId'))
    if not isinstance(cd, dict):
        return []
    out = []
    for c in cd.get('children', []):
        wd = c.get('Data') or handles.get(c.get('HandleRefId'))
        if isinstance(wd, dict):
            out.append(wd)
    return out


def collect_handles(root):
    handles = {}
    def _col(o):
        if isinstance(o, dict):
            if 'HandleId' in o and 'Data' in o:
                handles[o['HandleId']] = o['Data']
            for v in o.values():
                _col(v)
        elif isinstance(o, list):
            for v in o:
                _col(v)
    _col(root)
    return handles


def iter_library_roots(doc):
    """Yield `(container, root_widget, handles)` for BOTH `package` (authoring) and `packageData` (runtime!)
    of every library item. REDengine loads `packageData.Data.Chunks` at runtime, so patching only `package`
    is silently ignored by the game!"""
    for li in doc['Data']['RootChunk']['libraryItems']:
        pkg = li.get('package')
        if isinstance(pkg, dict) and isinstance(pkg.get('Data'), dict):
            item = pkg['Data'].get('File', {}).get('RootChunk')
            if isinstance(item, dict) and 'rootWidget' in item:
                handles = collect_handles(item)
                rw = item['rootWidget']
                root = rw.get('Data') or handles.get(rw.get('HandleRefId')) if isinstance(rw, dict) else None
                if isinstance(root, dict):
                    yield item, root, handles
        pdata = li.get('packageData')
        if isinstance(pdata, dict) and isinstance(pdata.get('Data'), dict):
            for ch in pdata['Data'].get('Chunks', []):
                if isinstance(ch, dict) and 'rootWidget' in ch:
                    handles = collect_handles(ch)
                    rw = ch['rootWidget']
                    root = rw.get('Data') or handles.get(rw.get('HandleRefId')) if isinstance(rw, dict) else None
                    if isinstance(root, dict):
                        yield ch, root, handles


def wname(w):
    n = w.get('name')
    return n.get('$value', '') if isinstance(n, dict) else ''


def patch_kanetsugu(doc):
    hits = {'DOT': 0, 'shift30': 0, 'mg30': 0}
    for w in walk_widgets(doc):
        n = wname(w)
        tr = w['renderTransform']['translation']
        mg = w['layout']['margin']
        if n == 'DOT':
            assert abs(tr['Y'] - 32.0) < 0.01, f'unexpected DOT tr.Y={tr["Y"]}'
            tr['Y'] = 0.0
            hits['DOT'] += 1
        elif n in ('hairH', 'hairV', 'adsdummy', 'fluffSides', 'chargebar', 'dot1', 'dot2', 'dot3', 'riski', 'frame'):
            tr['Y'] = round(tr['Y'] - 30.0, 4)
            hits['shift30'] += 1
        elif n in ('orbitalFrame', 'black'):
            assert abs(mg['top'] - 60.0) < 0.01, f'unexpected {n} mg.top={mg["top"]}'
            mg['top'] = 30.0
            hits['mg30'] += 1
    assert hits['DOT'] >= 2, hits
    assert hits['shift30'] >= 10, hits
    assert hits['mg30'] >= 2, hits
    print('  kanetsugu patched:', hits)


def patch_generic_short_03(doc):
    hits = {'g9': 0, 'main_': 0, 'dot': 0}
    for w in walk_widgets(doc):
        n = wname(w)
        mg = w['layout']['margin']
        if n == 'g9':
            mg['top'] = 0.0
            hits['g9'] += 1
        elif n == 'main_':
            mg['top'] = 0.0
            hits['main_'] += 1
        elif n == 'dot':
            mg['left'] = 0.0
            mg['top'] = 0.0
            hits['dot'] += 1
    assert hits['g9'] >= 1 and hits['main_'] >= 1 and hits['dot'] >= 2, hits
    print('  generic_scope_01_rear patched:', hits)


def patch_long_04_mesh(doc, is_rear):
    blob = doc['Data']['RootChunk']['renderResourceBlob']['Data']
    hdr = blob['header']
    c0 = hdr['renderChunkInfos'][0]
    uv_off = c0['chunkVertices']['byteOffsets']['Elements'][1]
    uv_stride = c0['chunkVertices']['vertexLayout']['slotStrides']['Elements'][1]
    nverts = c0['numVertices']
    buf = bytearray(base64.b64decode(blob['renderBuffer']['Bytes']))
    vs_after = []
    for i in range(nverts):
        off = uv_off + i * uv_stride
        u, v = struct.unpack_from('<2e', buf, off)
        if is_rear:
            v_new = v * 2.0
        else:
            v_new = (v - 0.5) * 2.0
        v_new = max(0.0, min(1.0, v_new))
        struct.pack_into('<2e', buf, off, u, v_new)
        vs_after.append(round(v_new, 4))
    assert min(vs_after) == 0.0 and max(vs_after) == 1.0, vs_after
    blob['renderBuffer']['Bytes'] = base64.b64encode(bytes(buf)).decode('ascii')
    print(f'  long_04_{"rear" if is_rear else "front"}.mesh UV v remapped -> {vs_after}')


def patch_long_04_back(doc):
    hits = {'tests1': 0, 'aim_child': 0, 'corners': 0}
    for w in walk_widgets(doc):
        n = wname(w)
        mg = w['layout']['margin']
        if n == 'tests1':
            # Center children (at local x=-34, y=204.027756 inside 550x400 with pivot (0.5, 0.5)):
            # With scale=(0.5, 1.0) (preserves physical 1:1 circle on 39.78x19.89 mm full-UV quad):
            #   screen_x = 135.5 + 275 + 0.5 * (-34.0 - 275) = 256.000
            #   screen_y = 51.972244 + 200 + 1.0 * (204.027756 - 200) = 256.000
            w['renderTransform']['scale']['Y'] = 1.0
            mg['left'] = 135.5
            mg['top'] = 51.972244
            hits['tests1'] += 1
        elif n in ('cursor', 'inkCircleWidget17'):
            mg['left'] = -34.0
            hits['aim_child'] += 1
        elif n == 'corners_464x208':
            mg['left'] = 0.0
            mg['top'] = 0.0
            hits['corners'] += 1
    assert hits['tests1'] >= 1 and hits['aim_child'] >= 3 and hits['corners'] >= 1, hits
    print('  scope_long_04_01_back patched:', hits)


def patch_long_04_front(doc):
    hits = {'corners': 0, 'chargeBar': 0, 'shifted': 0}
    for _item, root, handles in iter_library_roots(doc):
        for child in direct_children(root, handles):
            n = wname(child)
            mg = child['layout']['margin']
            tr = child['renderTransform']['translation']
            if n in ('corners_750x370', 'corners_2', 'corners_3', 'corners_4'):
                mg['left'] = 0.0
                mg['top'] = 0.0
                hits['corners'] += 1
            elif n == 'chargeBar':
                tr['Y'] = round(tr['Y'] + 128.0, 4)
                hits['chargeBar'] += 1
            elif n in ('range', '10', 'grid', 'grid_target_old'):
                mg['top'] = round(mg['top'] + 128.0, 4)
                hits['shifted'] += 1
    assert hits['corners'] >= 8 and hits['chargeBar'] >= 2, hits
    print('  scope_long_04_01_front patched:', hits)


def patch_scope_06(doc, is_back):
    hits = {'root': 0, 'dot1': 0, 'topleft_shifted': 0, 'front_dot': 0}
    for _item, root, handles in iter_library_roots(doc):
        assert wname(root) == 'scope_06', wname(root)
        assert abs(root['size']['X'] - 600.0) < 0.01 and abs(root['size']['Y'] - 400.0) < 0.01, root['size']
        root['size']['Y'] = 600.0
        hits['root'] += 1
        for child in direct_children(root, handles):
            n = wname(child)
            lay = child['layout']
            mg = lay['margin']
            if is_back and n == 'dot1':
                lay['anchorPoint']['Y'] = 0.5
                hits['dot1'] += 1
            elif lay['anchor'] == 'TopLeft':
                mg['top'] = round(mg['top'] + 100.0, 4)
                hits['topleft_shifted'] += 1
            elif (not is_back) and n == 'dot3by3':
                mg['top'] = 0.0
                hits['front_dot'] += 1
            elif (not is_back) and n in ('cross', 'crossHover'):
                for sub in direct_children(child, handles):
                    smg = sub['layout']['margin']
                    if abs(smg['top'] - 2.0) < 0.01:
                        smg['top'] = 0.0
                        hits['front_dot'] += 1
    assert hits['root'] >= 2, hits
    if is_back:
        assert hits['dot1'] >= 2, hits
    print(f'  scope_06_{"back" if is_back else "front"} patched (package + packageData):', hits)


def patch_short_01_04(doc, label):
    hits = {'main_': 0, 'dots': 0}
    for w in walk_widgets(doc):
        n = wname(w)
        mg = w['layout']['margin']
        if n == 'main_':
            mg['top'] = 0.0
            hits['main_'] += 1
        elif n in ('dot', 'dot1', 'dot2', 'dot3'):
            mg['left'] = 0.0
            mg['top'] = 0.0
            hits['dots'] += 1
    assert hits['main_'] >= 1 and hits['dots'] >= 2, hits
    print(f'  {label} patched:', hits)


def patch_a77(doc):
    # Fix both the -8 px vertical offset AND the <1024 px canvas bug (`600x600` in a 1024x1024 optics
    # quadrant caused REDengine to render Handyman at 1:1 in the top-left 58.6%, shifting crosshair to 29.3%!).
    S = 1024.0 / 600.0
    hits = {'root': 0, 'centered_fix': 0, 'children': 0}
    for _item, root, handles in iter_library_roots(doc):
        assert wname(root) == 'softsysa77l', wname(root)
        root['size']['X'] = 1024.0
        root['size']['Y'] = 1024.0
        hits['root'] += 1
        for child in direct_children(root, handles):
            n = wname(child)
            tr = child['renderTransform']['translation']
            sc = child['renderTransform']['scale']
            mg = child['layout']['margin']
            anc = child['layout']['anchor']
            if n in ('centerDot', 'reload', 'borderBoxTransp', 'glow', 'hairH', 'hairV'):
                assert abs(tr['Y'] - (-8.0)) < 0.01, f'{n} tr.Y={tr["Y"]}'
                tr['Y'] = 0.0
                hits['centered_fix'] += 1
            if n == 'hairH':
                child['size']['Y'] = round(child['size']['Y'] * S, 4)
            elif n == 'hairV':
                child['size']['X'] = round(child['size']['X'] * S, 4)
            elif anc == 'TopLeft':
                child['renderTransformPivot'] = {'$type': 'Vector2', 'X': 0.0, 'Y': 0.0}
                tr['X'] = round(tr['X'] * S, 4)
                tr['Y'] = round(tr['Y'] * S, 4)
                mg['left'] = round(mg['left'] * S, 4)
                mg['top'] = round(mg['top'] * S, 4)
                sc['X'] = round(sc['X'] * S, 6)
                sc['Y'] = round(sc['Y'] * S, 6)
            else:
                tr['X'] = round(tr['X'] * S, 4)
                tr['Y'] = round(tr['Y'] * S, 4)
                sc['X'] = round(sc['X'] * S, 6)
                sc['Y'] = round(sc['Y'] * S, 6)
            hits['children'] += 1
    assert hits['root'] >= 2 and hits['centered_fix'] >= 12, hits
    print('  a77 patched (package + packageData, centered + 600->1024):', hits)


def patch_osprey(doc):
    # Fix the <1024 px canvas bug (`700x524` in a 1024x1024 optics quadrant caused REDengine to render
    # Osprey's reticle at 1:1 in the top-left 68.4%, shifting dot from (0.500, 0.374) to (0.342, 0.256)!).
    # Resize root to (1024.0, 766.53714) (exact same aspect 700/524 = 1.3358779 matching osprey_surface.mesh)
    # and scale `vertical` & `scanline` by S = 1024/700 about pivot (0, 0) in BOTH package and packageData!
    S = 1024.0 / 700.0
    new_w = 1024.0
    new_h = round(524.0 * S, 5)
    hits = {'root': 0, 'vertical': 0, 'scanline': 0, 'bg': 0}
    for _item, root, handles in iter_library_roots(doc):
        assert abs(root['size']['X'] - 700.0) < 0.01 and abs(root['size']['Y'] - 524.0) < 0.01, root['size']
        root['size']['X'] = new_w
        root['size']['Y'] = new_h
        hits['root'] += 1
        for child in direct_children(root, handles):
            n = wname(child)
            if n == 'vertical':
                child['renderTransformPivot'] = {'$type': 'Vector2', 'X': 0.0, 'Y': 0.0}
                child['renderTransform']['scale']['X'] = round(child['renderTransform']['scale']['X'] * S, 7)
                child['renderTransform']['scale']['Y'] = round(child['renderTransform']['scale']['Y'] * S, 7)
                hits['vertical'] += 1
            elif n == 'scanline':
                child['renderTransformPivot'] = {'$type': 'Vector2', 'X': 0.0, 'Y': 0.0}
                child['renderTransform']['scale']['X'] = round(child['renderTransform']['scale']['X'] * S, 7)
                child['renderTransform']['scale']['Y'] = round(child['renderTransform']['scale']['Y'] * S, 7)
                child['layout']['margin']['top'] = round(child['layout']['margin']['top'] * S, 4)
                hits['scanline'] += 1
            elif n == 'bg':
                child['size']['X'] = new_w
                child['size']['Y'] = new_h
                hits['bg'] += 1
    assert hits['root'] >= 2 and hits['vertical'] >= 2, hits
    print(f'  osprey patched (package + packageData, 700x524 -> {new_w}x{new_h}, S={S:.6f}):', hits)


def ensure_originals():
    orig_raw = WORK / 'orig_raw'
    orig_json = WORK / 'orig_json'
    orig_raw.mkdir(parents=True, exist_ok=True)
    orig_json.mkdir(parents=True, exist_ok=True)
    if not (orig_json / 'kanetsugu.inkwidget.json').exists():
        run_cli('unbundle', VR_ARCHIVE, '-o', orig_raw, '-r', r'kanetsugu\.inkwidget$')
    if not (orig_json / 'a77.inkwidget.json').exists():
        run_cli('unbundle', GAME_ARCH / 'content/basegame_4_gamedata.archive', '-o', orig_raw, '-r',
                r'(generic_scope_01_rear|scope_long_04_01_back|scope_long_04_01_front|scope_short_01_01_back|scope_short_04_01_back|a77)\.inkwidget$|w_att__scope_long_04_01_indicator_(rear|front)\.mesh$')
    if not (orig_json / 'osprey.inkwidget.json').exists() or not (orig_json / 'scope_06_back.inkwidget.json').exists():
        run_cli('unbundle', GAME_ARCH / 'ep1/ep1_2_gamedata.archive', '-o', orig_raw, '-r',
                r'(scope_06_(back|front)|osprey)\.inkwidget$')
    for raw_f in orig_raw.rglob('*'):
        if raw_f.is_file() and not (orig_json / (raw_f.name + '.json')).exists():
            run_cli('convert', 'serialize', raw_f, '-o', orig_json)
    return orig_json


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    orig_json = ensure_originals()
    patched_stage = WORK / 'patched_stage'
    if patched_stage.exists():
        shutil.rmtree(patched_stage)
    patched_stage.mkdir(parents=True)

    patchers = {
        'kanetsugu.inkwidget': patch_kanetsugu,
        'generic_scope_01_rear.inkwidget': patch_generic_short_03,
        'w_att__scope_long_04_01_indicator_rear.mesh': lambda d: patch_long_04_mesh(d, True),
        'w_att__scope_long_04_01_indicator_front.mesh': lambda d: patch_long_04_mesh(d, False),
        'scope_long_04_01_back.inkwidget': patch_long_04_back,
        'scope_long_04_01_front.inkwidget': patch_long_04_front,
        'scope_06_back.inkwidget': lambda d: patch_scope_06(d, True),
        'scope_06_front.inkwidget': lambda d: patch_scope_06(d, False),
        'scope_short_01_01_back.inkwidget': lambda d: patch_short_01_04(d, 'scope_short_01_01_back'),
        'scope_short_04_01_back.inkwidget': lambda d: patch_short_01_04(d, 'scope_short_04_01_back'),
        'a77.inkwidget': patch_a77,
        'osprey.inkwidget': patch_osprey,
    }

    print('Patching 12 scope assets...')
    for fname, depot in DEPOT_FILES.items():
        src = orig_json / (fname + '.json')
        doc = json.loads(src.read_text(encoding='utf-8'))
        patchers[fname](doc)
        doc['Header']['ArchiveFileName'] = depot
        out_text = json.dumps(doc, separators=(',', ':')) + '\n'
        # Persist reproducible source JSON in mods/archive/source/raw
        repo_src = SOURCE_RAW / (depot.replace('\\', '/') + '.json')
        repo_src.parent.mkdir(parents=True, exist_ok=True)
        repo_src.write_text(out_text, encoding='utf-8', newline='\n')
        (patched_stage / (fname + '.json')).write_text(out_text, encoding='utf-8', newline='\n')

    print('Deserializing patched JSONs to CR2W...')
    run_cli('convert', 'deserialize', patched_stage, '-o', patched_stage)
    for fname in DEPOT_FILES:
        cooked = patched_stage / fname
        assert cooked.exists() and cooked.stat().st_size > 0, f'missing cooked {cooked}'

    # Safely unbundle current cyberpunkvrport.archive, overlay ONLY our 11 cooked files, and repack!
    old_size = VR_ARCHIVE.stat().st_size
    old_hash = sha256(VR_ARCHIVE)
    repack_dir = WORK / 'repack' / 'cyberpunkvrport'
    repack_out = WORK / 'out'
    for d in (repack_dir.parent, repack_out):
        if d.exists():
            shutil.rmtree(d)
    repack_dir.mkdir(parents=True)
    repack_out.mkdir(parents=True)

    print(f'Unbundling {VR_ARCHIVE} ({old_size:,} bytes, {old_hash[:16]})...')
    run_cli('unbundle', VR_ARCHIVE, '-o', repack_dir)
    before_count = sum(1 for p in repack_dir.rglob('*') if p.is_file())
    print(f'Unbundled {before_count} existing files')

    added = 0
    replaced = 0
    for fname, depot in DEPOT_FILES.items():
        dst = repack_dir / depot.replace('\\', '/')
        if dst.exists():
            replaced += 1
        else:
            added += 1
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(patched_stage / fname, dst)
    after_count = sum(1 for p in repack_dir.rglob('*') if p.is_file())
    print(f'Overlay complete: replaced={replaced}, added={added}, total={after_count}')
    assert after_count == before_count + added, (before_count, added, after_count)
    assert replaced >= 1, 'kanetsugu.inkwidget should already exist in cyberpunkvrport.archive'

    print('Packing updated cyberpunkvrport.archive...')
    run_cli('pack', repack_dir, '-o', repack_out)
    packed = repack_out / 'cyberpunkvrport.archive'
    new_size = packed.stat().st_size
    new_hash = sha256(packed)
    print(f'Packed {packed}: {new_size:,} bytes (delta {new_size - old_size:+,} bytes), sha256={new_hash[:16]}')
    assert new_size >= old_size - 65536, f'archive unexpectedly shrank: {old_size} -> {new_size}'

    # Copy to repo + deploy to game
    shutil.copyfile(packed, VR_ARCHIVE)
    shutil.copyfile(packed, DEPLOY_ARCHIVE)
    h_repo = sha256(VR_ARCHIVE)
    h_game = sha256(DEPLOY_ARCHIVE)
    assert h_repo == new_hash and h_game == new_hash
    print(f'DEPLOYED ARCHIVE OK: sha256={new_hash}')


if __name__ == '__main__':
    main()
