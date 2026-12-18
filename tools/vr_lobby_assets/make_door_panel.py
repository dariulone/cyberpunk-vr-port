"""Physical VR door touch panel asset builder (vrport\\ui\\vr_door_panel.mesh + materials).

Slim low-profile wide-screen touch panel (94 mm wide x 176 mm tall x 11 mm thin, with a thin 8.5 mm
bezel framing a large 77 mm x 159 mm glowing green/red touch screen) matched to the C++-baked
touch pose in `tools/door_pose_generator/door_pose_baker.cpp`.

Panel local frame:
  +X = right (looking at front face from player side), [-0.047, +0.047]
  -Y = outward normal toward player (back flush on door leaf at y = 0.000, front touch screen at y = -0.0115)
  +Z = up, [-0.088, +0.088]

Appearances (all preloaded with forceLoadAllAppearances = 1):
  green        openable interactive door
  green_touch  high-intensity pulse while hand magnetizes / activates
  red          Body / Tech skillcheck door (button interaction only)
  off          unlit dark glass

Usage:
    py -3.13 -B tools/vr_lobby_assets/make_door_panel.py            build mesh + materials and pack archive
    py -3.13 -B tools/vr_lobby_assets/make_door_panel.py mesh       build mesh + .mi JSONs
    py -3.13 -B tools/vr_lobby_assets/make_door_panel.py pack       unbundle current archive, add panel, repack
"""
import json
import math
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parents[1] / 'tools/ent')]
import gltf  # noqa: E402
import make_construct as C  # noqa: E402
import make_lobby_scene as S  # noqa: E402
import add_hold_components as H  # noqa: E402
from make_lobby_scene import cname, depot  # noqa: E402

ROOT = HERE.parents[1]
RAW = ROOT / 'mods/archive/source/raw/vrport/ui'
MATERIALS = RAW / 'door_panel'
WORK = ROOT / 'build/door-panel/work'
STAGE_PACK = ROOT / 'build/door-panel/pack/cyberpunkvrport'
STAGE_OUT = ROOT / 'build/door-panel/out'
ARCHIVE = ROOT / 'mods/archive/cyberpunkvrport.archive'
NAME = 'vr_door_panel'
DEPOT = 'vrport\\ui\\'

# Slim low-profile wide-screen door touch panel dimensions (metres)
HALF_W = 0.047        # 94 mm wide
HALF_H = 0.088        # 176 mm tall
DEPTH = 0.011         # 11 mm slim profile (front face at y = -0.011)
BACK_SKIRT = 0.003    # 3 mm rear mounting lip tucked into door leaf (y = +0.003) to eliminate edge gaps
BEVEL_D = 0.0025      # sleek 2.5 mm front chamfer depth
BEVEL_IN = 0.0025     # sleek 2.5 mm front chamfer inset
CORNER_R = 0.010      # rounded outer corners
CORNER_SEGS = 6

TRIM_W = 0.0415       # 83 mm dark anodized inner bezel (thin 5.5 mm outer rim)
TRIM_H = 0.0825       # 165 mm tall
BAR_W = 0.0385        # 77 mm wide glowing touch screen (3 mm thin inner black bezel)
BAR_H = 0.0795        # 159 mm tall glowing touch screen

METAL_BASE = 'engine\\materials\\metal_base.remt'
WHITE = 'engine\\textures\\editor\\white.xbm'

# Submesh chunk names (gltf.Builder sorts groups alphabetically -> chunk 0, 1, 2)
CHUNKS = ('0_body', '1_trim', '2_light')
APPEARANCES = ('green', 'green_touch', 'red', 'off')


def rounded_rect_loop(hw, hh, r, segs=CORNER_SEGS):
    """Counter-clockwise 2D (x, z) points around a rounded rectangle seen from -Y (front)."""
    r = min(r, hw * 0.9, hh * 0.9)
    pts = []
    # Corners: bottom-left (-,-), bottom-right (+,-), top-right (+,+), top-left (-,+)
    corners = [
        (-hw + r, -hh + r, math.pi, 1.5 * math.pi),
        (hw - r, -hh + r, 1.5 * math.pi, 2.0 * math.pi),
        (hw - r, hh - r, 0.0, 0.5 * math.pi),
        (-hw + r, hh - r, 0.5 * math.pi, math.pi),
    ]
    for cx, cz, a0, a1 in corners:
        for i in range(segs + 1):
            a = a0 + (a1 - a0) * i / segs
            pts.append((cx + r * math.cos(a), cz + r * math.sin(a)))
    return pts


def add_extruded_ring(b, group, loop_back, y_back, loop_front, y_front):
    """Connect two aligned loops (CCW seen from -Y) with outward-facing side quads."""
    n = len(loop_back)
    for i in range(n):
        j = (i + 1) % n
        x0b, z0b = loop_back[i]
        x1b, z1b = loop_back[j]
        x0f, z0f = loop_front[i]
        x1f, z1f = loop_front[j]
        # Viewed from outside, going i->j along front then j->i along back is CCW with outward normal
        b.quad(group, (x0f, y_front, z0f), (x1f, y_front, z1f), (x1b, y_back, z1b), (x0b, y_back, z0b))


def add_flat_annulus(b, group, outer, inner, y):
    """Flat face at y facing -Y (front), filling between outer and inner aligned loops."""
    n = len(outer)
    for i in range(n):
        j = (i + 1) % n
        xo0, zo0 = outer[i]
        xo1, zo1 = outer[j]
        xi0, zi0 = inner[i]
        xi1, zi1 = inner[j]
        b.quad(group, (xo0, y, zo0), (xo1, y, zo1), (xi1, y, zi1), (xi0, y, zi0))


def add_flat_cap_front(b, group, loop, y):
    """Convex polygon cap at y facing -Y (front)."""
    cx = sum(p[0] for p in loop) / len(loop)
    cz = sum(p[1] for p in loop) / len(loop)
    n = len(loop)
    for i in range(n):
        j = (i + 1) % n
        b.tri(group, (cx, y, cz), (loop[i][0], y, loop[i][1]), (loop[j][0], y, loop[j][1]))


def add_flat_cap_back(b, group, loop, y):
    """Convex polygon cap at y facing +Y (back wall side)."""
    cx = sum(p[0] for p in loop) / len(loop)
    cz = sum(p[1] for p in loop) / len(loop)
    n = len(loop)
    for i in range(n):
        j = (i + 1) % n
        b.tri(group, (cx, y, cz), (loop[j][0], y, loop[j][1]), (loop[i][0], y, loop[i][1]))


def geometry(path):
    b = gltf.Builder()
    # 0_body: slim dark gunmetal rounded-bevel housing (y = +0.003 rear lip -> y = -0.011 front face)
    outer_back = rounded_rect_loop(HALF_W, HALF_H, CORNER_R)
    outer_mid = rounded_rect_loop(HALF_W, HALF_H, CORNER_R)
    outer_front = rounded_rect_loop(HALF_W - BEVEL_IN, HALF_H - BEVEL_IN, CORNER_R - 0.002)
    trim_outer = rounded_rect_loop(TRIM_W, TRIM_H, 0.007)
    trim_inner = rounded_rect_loop(BAR_W, BAR_H, 0.005)

    add_extruded_ring(b, '0_body', outer_back, BACK_SKIRT, outer_mid, -(DEPTH - BEVEL_D))
    add_extruded_ring(b, '0_body', outer_mid, -(DEPTH - BEVEL_D), outer_front, -DEPTH)
    add_flat_annulus(b, '0_body', outer_front, trim_outer, -DEPTH)
    add_flat_cap_back(b, '0_body', outer_back, BACK_SKIRT)

    # 1_trim: thin dark anodized inner bezel framing the large glowing touch screen
    y_trim = -(DEPTH + 0.0002)
    add_extruded_ring(b, '1_trim', trim_outer, -DEPTH, trim_outer, y_trim)
    add_flat_annulus(b, '1_trim', trim_outer, trim_inner, y_trim)

    # 2_light: large crisp glowing touch screen protruding 0.5 mm cleanly forward of the bezel
    y_bar = -(DEPTH + 0.0005)
    bar_front = rounded_rect_loop(BAR_W - 0.0006, BAR_H - 0.0006, 0.0045)
    add_extruded_ring(b, '2_light', trim_inner, y_trim, bar_front, y_bar)
    add_flat_cap_front(b, '2_light', bar_front, y_bar)

    return b.write(str(path), NAME)


def pbr_values(base_rgba, metal, rough, emissive_rgb=None, emissive_ev=0.0):
    vals = [
        S.value('tex', 'BaseColor', WHITE),
        S.value('vec4', 'BaseColorScale', base_rgba),
        S.value('tex', 'Metalness', WHITE),
        S.value('float', 'MetalnessScale', metal),
        S.value('tex', 'Roughness', WHITE),
        S.value('float', 'RoughnessScale', rough),
    ]
    if emissive_rgb is not None and emissive_ev != 0.0:
        vals += [
            S.value('tex', 'Emissive', WHITE),
            S.value('color', 'EmissiveColor', emissive_rgb),
            S.value('float', 'EmissiveEV', emissive_ev),
        ]
    return vals


def materials():
    return {
        # Matte gunmetal dark housing
        'body': pbr_values((0.055, 0.062, 0.072, 1.0), 0.72, 0.34),
        # Deep black satin bezel around touch screen for high outdoor contrast
        'trim': pbr_values((0.014, 0.015, 0.018, 1.0), 0.25, 0.22),
        # Electric lime-green (openable interactive door)
        'green': pbr_values((0.03, 0.14, 0.02, 1.0), 0.0, 0.14, (88, 255, 38), 2.8),
        # Bright confirmation flash on touch/magnet snap
        'green_touch': pbr_values((0.10, 0.30, 0.06, 1.0), 0.0, 0.10, (175, 255, 130), 4.5),
        # Vivid crimson (Body / Tech skillcheck door)
        'red': pbr_values((0.14, 0.015, 0.015, 1.0), 0.0, 0.14, (255, 26, 20), 3.0),
        # Unlit dark glass when off
        'off': pbr_values((0.015, 0.018, 0.020, 1.0), 0.0, 0.20),
    }


def cmd_mesh():
    if WORK.exists():
        shutil.rmtree(WORK)
    WORK.mkdir(parents=True)
    tris = geometry(WORK / (NAME + '.glb'))
    shutil.copyfile(S.TEMPLATE_MESH, WORK / (NAME + '.mesh'))
    r = subprocess.run([str(S.CLI), 'import', str(WORK), '-o', str(WORK), '-k'], capture_output=True, text=True)
    if 'Imported 1/1 file(s)' not in r.stdout:
        print(r.stdout[-3000:], r.stderr[-2000:])
        raise SystemExit('door panel mesh import failed')
    S.run(S.CLI, 'convert', 'serialize', WORK, '-o', WORK, '-w', '*.mesh')
    doc = json.loads((WORK / (NAME + '.mesh.json')).read_text(encoding='utf-8-sig'))
    doc['Header']['ArchiveFileName'] = ''
    root = doc['Data']['RootChunk']
    infos = root['renderResourceBlob']['Data']['header']['renderChunkInfos']
    if len(infos) != len(CHUNKS):
        raise SystemExit(f'expected {len(CHUNKS)} chunks, got {len(infos)}')

    mats = materials()
    names = list(mats)
    base = H.max_handle(doc) + 1
    root['appearances'] = [
        {
            'HandleId': str(base + i),
            'Data': {
                '$type': 'meshMeshAppearance',
                'name': cname(app),
                'tags': [],
                'chunkMaterials': [cname('body'), cname('trim'), cname(app)],
            },
        }
        for i, app in enumerate(APPEARANCES)
    ]
    root['materialEntries'] = [
        {'$type': 'CMeshMaterialEntry', 'index': i, 'isLocalInstance': 0, 'name': cname(n)}
        for i, n in enumerate(names)
    ]
    root['externalMaterials'] = [
        {'DepotPath': depot(DEPOT + 'door_panel\\' + n + '.mi'), 'Flags': 'Default'}
        for n in names
    ]
    root['preloadExternalMaterials'] = []
    root['preloadLocalMaterialInstances'] = []
    root['localMaterialInstances'] = []
    root['localMaterialBuffer'] = {
        '$type': 'meshMeshMaterialBuffer',
        'materials': [],
        'rawData': None,
        'rawDataHeaders': [],
    }
    root['forceLoadAllAppearances'] = 1
    RAW.mkdir(parents=True, exist_ok=True)
    (RAW / (NAME + '.mesh.json')).write_text(json.dumps(doc, indent=1) + '\n', encoding='utf-8', newline='\n')
    if MATERIALS.exists():
        shutil.rmtree(MATERIALS)
    MATERIALS.mkdir(parents=True)
    for n, values in mats.items():
        (MATERIALS / (n + '.mi.json')).write_text(
            json.dumps(C.material_doc(values, METAL_BASE), indent=1) + '\n',
            encoding='utf-8',
            newline='\n',
        )
    print(f'door panel mesh: {len(CHUNKS)} chunks {tris}, {len(mats)} materials, appearances={APPEARANCES}')


def cmd_pack():
    # Unbundle CURRENT mods/archive/cyberpunkvrport.archive so every existing asset is 100% preserved!
    if STAGE_PACK.exists():
        shutil.rmtree(STAGE_PACK)
    STAGE_PACK.mkdir(parents=True)
    S.run(S.CLI, 'unbundle', ARCHIVE, '-o', STAGE_PACK)

    ui_dir = STAGE_PACK / 'vrport/ui'
    mat_dir = ui_dir / 'door_panel'
    ui_dir.mkdir(parents=True, exist_ok=True)
    if mat_dir.exists():
        shutil.rmtree(mat_dir)
    mat_dir.mkdir(parents=True)
    stale_ent = ui_dir / (NAME + '.ent')
    if stale_ent.exists():
        stale_ent.unlink()

    S.run(S.CLI, 'convert', 'deserialize', RAW / (NAME + '.mesh.json'), '-o', ui_dir)
    S.run(S.CLI, 'convert', 'deserialize', MATERIALS, '-o', mat_dir)

    print('door panel cooked files:', [p.name for p in sorted(mat_dir.glob('*'))], (ui_dir / (NAME + '.mesh')).stat().st_size)

    STAGE_OUT.mkdir(parents=True, exist_ok=True)
    S.run(S.CLI, 'pack', STAGE_PACK, '-o', STAGE_OUT)
    out_arc = STAGE_OUT / 'cyberpunkvrport.archive'
    for attempt in range(20):
        try:
            shutil.copyfile(out_arc, ARCHIVE)
            break
        except OSError:
            if attempt == 19:
                raise
            time.sleep(0.5)
    print(f'repacked {ARCHIVE} ({ARCHIVE.stat().st_size} bytes)')


if __name__ == '__main__':
    steps = sys.argv[1:] or ['mesh', 'pack']
    for step in steps:
        {'mesh': cmd_mesh, 'pack': cmd_pack}[step]()
