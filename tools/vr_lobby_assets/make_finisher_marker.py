"""Pure-geometric VR finisher / grab / pounce marker in world space (modeled on make_reach_marker.py).

Zero text, zero WorldWidgetComponent, zero offscreen ink RT VRAM.
Uses Cyberpunk's native post-TAA additive world-marker shader (`base\\fx\\shaders\\hud_markers_notxaa.mt`)
with 5 disjoint mesh components (chunkMask bits) switched instantaneously via `component_change_appearance`:

  - `strike_ready` : Kiroshi segmented reticle (4 outer arcs + 4 cardinal ticks + inner ring + center diamond) in Kiroshi Cyan
  - `strike_armed` : Tighter reticle + bold diagonal X-slash chevrons in blazing Crimson Red (when RT/LT trigger is held)
  - `grab_ready`   : Cybernetic 4-claw caliper brackets + opposing side clamp arcs in warm Kiroshi Amber (Savage Sling grab!)
  - `grab_held`    : Tightened locked caliper + outward launch chevrons in hot White-Gold (carrying grabbed enemy!)
  - `pounce_ready` : Outer Kiroshi diamond + twin inward-converging dash chevrons in electric Gold-Yellow (#49 Pounce!)

Usage:
    py -3.13 -B tools/vr_lobby_assets/make_finisher_marker.py            build mesh, entity, preview, and pack archive
    py -3.13 -B tools/vr_lobby_assets/make_finisher_marker.py mesh       build mesh + .mi JSONs + preview PNG
    py -3.13 -B tools/vr_lobby_assets/make_finisher_marker.py entity     build entity JSON
    py -3.13 -B tools/vr_lobby_assets/make_finisher_marker.py pack       unbundle current archive, add assets, repack & deploy
"""
import copy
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
MATERIALS = RAW / 'finisher_marker'
WORK = ROOT / 'build/finisher-marker/work'
STAGE_PACK = ROOT / 'build/finisher-marker/pack/cyberpunkvrport'
STAGE_OUT = ROOT / 'build/finisher-marker/out'
ARCHIVE = ROOT / 'mods/archive/cyberpunkvrport.archive'
GAME_ARCHIVE = S.GAME / 'cyberpunkvrport/archive/cyberpunkvrport.archive'
NAME = 'vr_finisher_marker'
DEPOT = 'vrport\\ui\\'
BASEGAME_ENGINE = S.GAME / 'archive/pc/content/basegame_1_engine.archive'
STEALTH_MAPPIN_REL = 'base/gameplay/gui/widgets/mappins/stealth/stealth_default_mappin.inkwidget'
STEALTH_MAPPIN_WORK = ROOT / 'build/finisher-marker/work_stealth'
STEALTH_MAPPIN_OUT_JSON = ROOT / 'mods/archive/source/raw/base/gameplay/gui/widgets/mappins/stealth/stealth_default_mappin.inkwidget.json'
HINTS_ATLAS = 'vrport\\ui\\vr_hud_hints.inkatlas'

MARKER_MATERIAL = 'base\\fx\\shaders\\hud_markers_notxaa.mt'
WHITE_TEXTURE = 'engine\\textures\\editor\\white.xbm'
AUTO_HIDE = 100.0
SOFT = 2.65
STRENGTH = {'line': 0.96, 'soft': 0.22}

LOOK = [
    S.value('tex', 'Diffuse', WHITE_TEXTURE),
    S.value('float', 'AdditiveAlphaBlend', 1.0),
    S.value('float', 'UseOnMeshes', 1.0),
    S.value('float', 'TillingX', 1.0),
    S.value('float', 'TillingY', 1.0),
]

# Linear RGB colours + HDR gain per part (cleanly distinguishable silhouettes AND palette!)
PART_SPECS = [
    ('strike_ready', 'p0', (0.86, 0.99, 1.00), (0.16, 0.86, 1.00), 3.3),   # Kiroshi Cyan
    ('strike_armed', 'p1', (1.00, 0.84, 0.80), (1.00, 0.14, 0.12), 4.4),   # Blazing Crimson Red
    ('grab_ready',   'p2', (1.00, 0.86, 0.42), (1.00, 0.50, 0.06), 3.6),   # Warm Cybernetic Amber
    ('grab_held',    'p3', (1.00, 0.97, 0.78), (1.00, 0.72, 0.10), 4.5),   # Hot White-Gold
    ('pounce_ready', 'p4', (1.00, 0.96, 0.50), (1.00, 0.80, 0.08), 3.8),   # Electric Kiroshi Gold
]

APPEARANCES = ('off', 'on', 'pulse')


def parts():
    return {name: [(f'{pfx}_line', 'line'), (f'{pfx}_soft', 'soft')] for name, pfx, _, _, _ in PART_SPECS}


def chunk_order():
    return sorted(g for ps in parts().values() for g, _ in ps)


def mat_name(part, kind, app):
    if app == 'off':
        return 'off'
    return f'{part}_{kind}_{app}'


# ---------------------------------------------------------------- Geometry primitives (flat X-Z, facing -Y)

# Global geometric scale (0.50 = ~12 cm compact Kiroshi chest reticle)
MARKER_SCALE = 0.50


def pt(x, z):
    return (x * MARKER_SCALE, 0.0, z * MARKER_SCALE)


def add_bar(b, group, x1, z1, x2, z2, width, record=None):
    dx, dz = x2 - x1, z2 - z1
    length = math.hypot(dx, dz)
    if length < 1e-6:
        return
    nx, nz = -dz / length * width / 2.0, dx / length * width / 2.0
    p0 = (x1 - nx, z1 - nz)
    p1 = (x2 - nx, z2 - nz)
    p2 = (x2 + nx, z2 + nz)
    p3 = (x1 + nx, z1 + nz)
    b.quad(group, pt(*p0), pt(*p1), pt(*p2), pt(*p3))
    if record is not None:
        record.append((p0, p1, p2, p3))


def add_arc(b, group, radius, width, a0_deg, a1_deg, segs=18, record=None):
    a0, a1 = math.radians(a0_deg), math.radians(a1_deg)
    r0, r1 = radius - width / 2.0, radius + width / 2.0
    for i in range(segs):
        t0 = a0 + (a1 - a0) * i / segs
        t1 = a0 + (a1 - a0) * (i + 1) / segs
        p0 = (r0 * math.cos(t0), r0 * math.sin(t0))
        p1 = (r1 * math.cos(t0), r1 * math.sin(t0))
        p2 = (r1 * math.cos(t1), r1 * math.sin(t1))
        p3 = (r0 * math.cos(t1), r0 * math.sin(t1))
        b.quad(group, pt(*p0), pt(*p1), pt(*p2), pt(*p3))
        if record is not None:
            record.append((p0, p1, p2, p3))


def add_diamond(b, group, radius, width, record=None):
    pts = [(0.0, radius), (radius, 0.0), (0.0, -radius), (-radius, 0.0)]
    for i in range(4):
        x1, z1 = pts[i]
        x2, z2 = pts[(i + 1) % 4]
        add_bar(b, group, x1, z1, x2, z2, width, record)


def add_filled_diamond(b, group, radius, record=None):
    p0, p1, p2, p3 = (0.0, radius), (radius, 0.0), (0.0, -radius), (-radius, 0.0)
    b.quad(group, pt(*p0), pt(*p1), pt(*p2), pt(*p3))
    if record is not None:
        record.append((p0, p1, p2, p3))


def draw_strike_ready(b, g_line, g_soft, rec=None):
    """Kiroshi segmented finisher reticle: 4 arcs + 4 cardinal outer ticks + inner thin ring + center diamond."""
    for grp, mult, r_out in ((g_line, 1.0, rec), (g_soft, SOFT, None)):
        # 4 outer arcs centered on N/E/S/W with clean diagonal gaps
        for center_deg in (0, 90, 180, 270):
            add_arc(b, grp, 0.095, 0.0068 * mult, center_deg - 32, center_deg + 32, segs=14, record=r_out)
        # 4 crisp cardinal outer ticks
        for ang in (0, 90, 180, 270):
            rad = math.radians(ang)
            ca, sa = math.cos(rad), math.sin(rad)
            add_bar(b, grp, ca * 0.104, sa * 0.104, ca * 0.124, sa * 0.124, 0.0056 * mult, record=r_out)
        # Thin inner targeting ring
        add_arc(b, grp, 0.052, 0.0040 * mult, 0, 360, segs=40, record=r_out)
        # Sharp center diamond dot
        add_filled_diamond(b, grp, 0.011 * (1.0 if mult == 1.0 else 1.55), record=r_out)


def draw_strike_armed(b, g_line, g_soft, rec=None):
    """Armed crimson finisher lock: tighter double reticle + 4 diagonal slash chevrons cutting inward."""
    for grp, mult, r_out in ((g_line, 1.0, rec), (g_soft, SOFT, None)):
        for center_deg in (0, 90, 180, 270):
            add_arc(b, grp, 0.080, 0.0076 * mult, center_deg - 30, center_deg + 30, segs=14, record=r_out)
        # 4 sharp inward diagonal slash wedges (45, 135, 225, 315 deg)
        for ang in (45, 135, 225, 315):
            rad = math.radians(ang)
            ca, sa = math.cos(rad), math.sin(rad)
            add_bar(b, grp, ca * 0.036, sa * 0.036, ca * 0.112, sa * 0.112, 0.0072 * mult, record=r_out)
        # Hollow crisp inner diamond
        add_diamond(b, grp, 0.030, 0.0055 * mult, record=r_out)


def draw_grab_caliper(b, g_line, g_soft, scale=1.0, launch_wings=False, rec=None):
    """Distinct cybernetic claw / caliper brackets for Savage Sling GRAB — unmistakable vs circular reticle."""
    s = scale
    for grp, mult, r_out in ((g_line, 1.0, rec), (g_soft, SOFT, None)):
        # Heavy opposing left & right jaw arcs (claw pincers)
        add_arc(b, grp, 0.098 * s, 0.0090 * mult, -50, 50, segs=18, record=r_out)
        add_arc(b, grp, 0.098 * s, 0.0090 * mult, 130, 230, segs=18, record=r_out)
        # 4 inward-hooking claw tips at the ends of the jaws
        for sx in (-1.0, 1.0):
            for sz in (-1.0, 1.0):
                x0 = sx * 0.098 * s * math.cos(math.radians(50))
                z0 = sz * 0.098 * s * math.sin(math.radians(50))
                add_bar(b, grp, x0, z0, x0 - sx * 0.028 * s, z0 - sz * 0.012 * s, 0.0078 * mult, record=r_out)
                # Horizontal side jaw grip tooth pointing straight inward
                add_bar(b, grp, sx * 0.098 * s, 0.0, sx * 0.064 * s, 0.0, 0.0072 * mult, record=r_out)
        # Inner twin vertical grip clamp bars
        for sx in (-1.0, 1.0):
            add_bar(b, grp, sx * 0.034 * s, -0.032 * s, sx * 0.034 * s, 0.032 * s, 0.0056 * mult, record=r_out)
        # Extra upward launch chevron when actively holding/ready to throw
        if launch_wings:
            w = 0.0068 * mult
            add_bar(b, grp, -0.038 * s, 0.088 * s, 0.0, 0.122 * s, w, record=r_out)
            add_bar(b, grp, 0.038 * s, 0.088 * s, 0.0, 0.122 * s, w, record=r_out)
            add_bar(b, grp, -0.038 * s, -0.088 * s, 0.0, -0.122 * s, w, record=r_out)
            add_bar(b, grp, 0.038 * s, -0.088 * s, 0.0, -0.122 * s, w, record=r_out)


def draw_pounce_ready(b, g_line, g_soft, rec=None):
    """Distinct Pounce ranged lock: outer diamond frame + converging left/right/top/bottom dash chevrons."""
    for grp, mult, r_out in ((g_line, 1.0, rec), (g_soft, SOFT, None)):
        # Outer tilted diamond frame
        add_diamond(b, grp, 0.104, 0.0064 * mult, record=r_out)
        # Twin horizontal converging dash arrows (>>  <<)
        w = 0.0064 * mult
        for sx in (-1.0, 1.0):
            for offset in (0.044, 0.072):
                add_bar(b, grp, sx * (offset + 0.022), 0.024, sx * offset, 0.0, w, record=r_out)
                add_bar(b, grp, sx * (offset + 0.022), -0.024, sx * offset, 0.0, w, record=r_out)
        # Crisp center lock dot
        add_filled_diamond(b, grp, 0.013 * (1.0 if mult == 1.0 else 1.5), record=r_out)


def build_geometry(path):
    b = gltf.Builder()
    recs = {name: [] for name, _, _, _, _ in PART_SPECS}
    draw_strike_ready(b, 'p0_line', 'p0_soft', recs['strike_ready'])
    draw_strike_armed(b, 'p1_line', 'p1_soft', recs['strike_armed'])
    draw_grab_caliper(b, 'p2_line', 'p2_soft', scale=1.0, launch_wings=False, rec=recs['grab_ready'])
    draw_grab_caliper(b, 'p3_line', 'p3_soft', scale=0.82, launch_wings=True, rec=recs['grab_held'])
    draw_pounce_ready(b, 'p4_line', 'p4_soft', recs['pounce_ready'])
    tris = b.write(str(path), NAME)
    render_preview_png(recs)
    return tris


def render_preview_png(recs):
    try:
        from PIL import Image, ImageDraw
    except ImportError:
        return
    tile = 280
    im = Image.new('RGB', (tile * len(PART_SPECS), tile + 36), (14, 18, 26))
    dr = ImageDraw.Draw(im)
    for idx, (name, _, line_c, soft_c, _) in enumerate(PART_SPECS):
        ox = idx * tile + tile // 2
        oy = tile // 2
        sc = tile * 3.4
        c_soft = tuple(int(min(255, round(v * 180))) for v in soft_c)
        c_line = tuple(int(min(255, round(v * 255))) for v in line_c)
        for q in recs[name]:
            poly = [(ox + x * sc, oy - z * sc) for x, z in q]
            dr.polygon(poly, fill=c_line, outline=c_soft)
        dr.text((idx * tile + 14, tile + 10), name, fill=c_line)
    out = ROOT / 'build/finisher-marker/preview.png'
    out.parent.mkdir(parents=True, exist_ok=True)
    im.save(out)
    print(f'preview rendered: {out}')


# ---------------------------------------------------------------- Materials

def srgb8(v):
    v = max(0.0, min(1.0, v))
    return round(255 * (12.92 * v if v <= 0.0031308 else 1.055 * v ** (1 / 2.4) - 0.055))


def look(colour, strength):
    return LOOK + [
        S.value('color', 'Color', colour),
        S.value('color', 'Second_Color', colour),
        S.value('float', 'ColorMultiplier', round(strength, 4)),
    ]


def build_materials():
    out = {'off': look((0, 0, 0), 0.0)}
    for name, _, line_rgb, soft_rgb, gain in PART_SPECS:
        cols = {
            'line': tuple(srgb8(c) for c in line_rgb),
            'soft': tuple(srgb8(c) for c in soft_rgb),
        }
        for kind in ('line', 'soft'):
            for app, mult in (('on', 1.0), ('pulse', 1.32)):
                out[mat_name(name, kind, app)] = look(cols[kind], gain * STRENGTH[kind] * mult)
    return out


# ---------------------------------------------------------------- Native Enemy Mappin Hint (stealth_default_mappin.inkwidget)

def _next_handle_id(node):
    hi = [0]
    def walk(x):
        if isinstance(x, dict):
            hid = x.get('HandleId')
            if isinstance(hid, str) and hid.isdigit():
                hi[0] = max(hi[0], int(hid))
            for v in x.values():
                walk(v)
        elif isinstance(x, list):
            for v in x:
                walk(v)
    walk(node)
    return hi[0] + 1


def _ink_image(hid, parent_hid, name, size_xy, margin_left, part, visible, color_rgb):
    r, g, b = color_rgb
    return {
        'HandleId': str(hid),
        'Data': {
            '$type': 'inkImageWidget',
            'affectsLayoutWhenHidden': 0,
            'backendData': None,
            'canSupportFocus': 0,
            'contentHAlign': 'Fill',
            'contentVAlign': 'Fill',
            'effects': [],
            'externalDynamicTexture': cname('None'),
            'fitToContent': 0,
            'horizontalTileCrop': 0,
            'isInteractive': 0,
            'layout': {
                '$type': 'inkWidgetLayout',
                'anchor': 'Centered',
                'anchorPoint': {'$type': 'Vector2', 'X': 0.5, 'Y': 0.5},
                'HAlign': 'Center',
                'margin': {'$type': 'inkMargin', 'bottom': 0, 'left': margin_left, 'right': 0, 'top': 0},
                'padding': {'$type': 'inkMargin', 'bottom': 0, 'left': 0, 'right': 0, 'top': 0},
                'sizeCoefficient': 1,
                'sizeRule': 'Fixed',
                'VAlign': 'Center',
            },
            'logicController': None,
            'mirrorType': 'NoMirror',
            'name': cname(name),
            'nineSliceScale': {'$type': 'inkMargin', 'bottom': 0, 'left': 0, 'right': 0, 'top': 0},
            'opacity': 1,
            'parentWidget': {'HandleRefId': str(parent_hid)},
            'propertyManager': None,
            'renderTransform': {
                '$type': 'inkUITransform',
                'rotation': 0,
                'scale': {'$type': 'Vector2', 'X': 1, 'Y': 1},
                'shear': {'$type': 'Vector2', 'X': 0, 'Y': 0},
                'translation': {'$type': 'Vector2', 'X': 0, 'Y': 0},
            },
            'renderTransformPivot': {'$type': 'Vector2', 'X': 0.5, 'Y': 0.5},
            'secondaryControllers': [],
            'size': {'$type': 'Vector2', 'X': size_xy[0], 'Y': size_xy[1]},
            'state': cname('Default'),
            'style': None,
            'textureAtlas': {'DepotPath': depot(HINTS_ATLAS), 'Flags': 'Soft'},
            'texturePart': cname(part),
            'tileHAlign': 'Left',
            'tileType': 'NoTile',
            'tileVAlign': 'Top',
            'tintColor': {'$type': 'HDRColor', 'Alpha': 1.0, 'Blue': b, 'Green': g, 'Red': r},
            'useExternalDynamicTexture': 0,
            'useNineSliceScale': 0,
            'userData': [],
            'verticalTileCrop': 0,
            'visible': 1 if visible else 0,
        },
    }


def _ink_rect(hid, parent_hid, name, size_xy, color_rgb):
    r, g, b = color_rgb
    return {
        'HandleId': str(hid),
        'Data': {
            '$type': 'inkRectangleWidget',
            'affectsLayoutWhenHidden': 0,
            'backendData': None,
            'canSupportFocus': 0,
            'effects': [],
            'fitToContent': 0,
            'isInteractive': 0,
            'layout': {
                '$type': 'inkWidgetLayout',
                'anchor': 'Centered',
                'anchorPoint': {'$type': 'Vector2', 'X': 0.5, 'Y': 0.5},
                'HAlign': 'Center',
                'margin': {'$type': 'inkMargin', 'bottom': 0, 'left': 0, 'right': 0, 'top': 0},
                'padding': {'$type': 'inkMargin', 'bottom': 0, 'left': 0, 'right': 0, 'top': 0},
                'sizeCoefficient': 1,
                'sizeRule': 'Fixed',
                'VAlign': 'Center',
            },
            'logicController': None,
            'name': cname(name),
            'opacity': 1,
            'parentWidget': {'HandleRefId': str(parent_hid)},
            'propertyManager': None,
            'renderTransform': {
                '$type': 'inkUITransform',
                'rotation': 0,
                'scale': {'$type': 'Vector2', 'X': 1, 'Y': 1},
                'shear': {'$type': 'Vector2', 'X': 0, 'Y': 0},
                'translation': {'$type': 'Vector2', 'X': 0, 'Y': 0},
            },
            'renderTransformPivot': {'$type': 'Vector2', 'X': 0.5, 'Y': 0.5},
            'secondaryControllers': [],
            'size': {'$type': 'Vector2', 'X': size_xy[0], 'Y': size_xy[1]},
            'state': cname('Default'),
            'style': None,
            'tintColor': {'$type': 'HDRColor', 'Alpha': 1.0, 'Blue': b, 'Green': g, 'Red': r},
            'userData': [],
            'visible': 1,
        },
    }


def _build_hint_container(root_hid, hid):
    hint_hid = hid
    hint_children_hid = hid + 1
    icon1_hid = hid + 2
    plus_hid = hid + 3
    plus_children_hid = hid + 4
    plus_h_hid = hid + 5
    plus_v_hid = hid + 6
    icon2_hid = hid + 7

    cyan = (0.22, 0.94, 1.00)
    gold = (1.00, 0.88, 0.24)

    plus_widget = {
        'HandleId': str(plus_hid),
        'Data': {
            '$type': 'inkCanvasWidget',
            'affectsLayoutWhenHidden': 0,
            'backendData': None,
            'canSupportFocus': 0,
            'childMargin': {'$type': 'inkMargin', 'bottom': 0, 'left': 0, 'right': 0, 'top': 0},
            'childOrder': 'Backward',
            'children': {
                'HandleId': str(plus_children_hid),
                'Data': {
                    '$type': 'inkMultiChildren',
                    'children': [
                        _ink_rect(plus_h_hid, plus_hid, 'vrHintPlusH', (18, 4), gold),
                        _ink_rect(plus_v_hid, plus_hid, 'vrHintPlusV', (4, 18), gold),
                    ],
                },
            },
            'effects': [],
            'fitToContent': 0,
            'isInteractive': 0,
            'layout': {
                '$type': 'inkWidgetLayout',
                'anchor': 'Centered',
                'anchorPoint': {'$type': 'Vector2', 'X': 0.5, 'Y': 0.5},
                'HAlign': 'Center',
                'margin': {'$type': 'inkMargin', 'bottom': 0, 'left': 0, 'right': 0, 'top': 0},
                'padding': {'$type': 'inkMargin', 'bottom': 0, 'left': 0, 'right': 0, 'top': 0},
                'sizeCoefficient': 1,
                'sizeRule': 'Fixed',
                'VAlign': 'Center',
            },
            'logicController': None,
            'name': cname('vrHintPlus'),
            'opacity': 1,
            'parentWidget': {'HandleRefId': str(hint_hid)},
            'propertyManager': None,
            'proxyWidget': None,
            'renderTransform': {
                '$type': 'inkUITransform',
                'rotation': 0,
                'scale': {'$type': 'Vector2', 'X': 1, 'Y': 1},
                'shear': {'$type': 'Vector2', 'X': 0, 'Y': 0},
                'translation': {'$type': 'Vector2', 'X': 0, 'Y': 0},
            },
            'renderTransformPivot': {'$type': 'Vector2', 'X': 0.5, 'Y': 0.5},
            'secondaryControllers': [],
            'size': {'$type': 'Vector2', 'X': 18, 'Y': 18},
            'state': cname('Default'),
            'style': None,
            'tintColor': {'$type': 'HDRColor', 'Alpha': 1.0, 'Blue': 1.0, 'Green': 1.0, 'Red': 1.0},
            'userData': [],
            'visible': 0,
        },
    }

    # Positioned directly above `objectMarker` (the red overhead arrow at margin.top=40, y=28..52):
    # Centered at y=-16 with height 76 -> bottom edge at y=+22, sitting cleanly right above the red arrow!
    return {
        'HandleId': str(hint_hid),
        'Data': {
            '$type': 'inkCanvasWidget',
            'affectsLayoutWhenHidden': 0,
            'backendData': None,
            'canSupportFocus': 0,
            'childMargin': {'$type': 'inkMargin', 'bottom': 0, 'left': 0, 'right': 0, 'top': 0},
            'childOrder': 'Backward',
            'children': {
                'HandleId': str(hint_children_hid),
                'Data': {
                    '$type': 'inkMultiChildren',
                    'children': [
                        _ink_image(icon1_hid, hint_hid, 'vrHintIcon1', (76, 76), 0, 'rt', True, cyan),
                        plus_widget,
                        _ink_image(icon2_hid, hint_hid, 'vrHintIcon2', (60, 60), 48, 'vr_grip_r', False, gold),
                    ],
                },
            },
            'effects': [],
            'fitToContent': 0,
            'isInteractive': 0,
            'layout': {
                '$type': 'inkWidgetLayout',
                'anchor': 'Centered',
                'anchorPoint': {'$type': 'Vector2', 'X': 0.5, 'Y': 0.5},
                'HAlign': 'Center',
                'margin': {'$type': 'inkMargin', 'bottom': 0, 'left': 0, 'right': 0, 'top': -16},
                'padding': {'$type': 'inkMargin', 'bottom': 0, 'left': 0, 'right': 0, 'top': 0},
                'sizeCoefficient': 1,
                'sizeRule': 'Fixed',
                'VAlign': 'Center',
            },
            'logicController': None,
            'name': cname('vrFinisherHint'),
            'opacity': 1,
            'parentWidget': {'HandleRefId': str(root_hid)},
            'propertyManager': None,
            'proxyWidget': None,
            'renderTransform': {
                '$type': 'inkUITransform',
                'rotation': 0,
                'scale': {'$type': 'Vector2', 'X': 1, 'Y': 1},
                'shear': {'$type': 'Vector2', 'X': 0, 'Y': 0},
                'translation': {'$type': 'Vector2', 'X': 0, 'Y': 0},
            },
            'renderTransformPivot': {'$type': 'Vector2', 'X': 0.5, 'Y': 0.5},
            'secondaryControllers': [],
            'size': {'$type': 'Vector2', 'X': 172, 'Y': 76},
            'state': cname('Default'),
            'style': None,
            'tintColor': {'$type': 'HDRColor', 'Alpha': 1.0, 'Blue': 1.0, 'Green': 1.0, 'Red': 1.0},
            'userData': [],
            'visible': 0,
        },
    }


def cmd_stealth_mappin():
    """Inject native `vrFinisherHint` widget into Cyberpunk's own `stealth_default_mappin.inkwidget`
    (both `package` and runtime `packageData`!) directly above the enemy's red overhead arrow (`objectMarker`),
    hidden by default and toggled from Rust."""
    if STEALTH_MAPPIN_WORK.exists():
        shutil.rmtree(STEALTH_MAPPIN_WORK)
    STEALTH_MAPPIN_WORK.mkdir(parents=True)
    S.run(S.CLI, 'unbundle', BASEGAME_ENGINE, '-o', STEALTH_MAPPIN_WORK, '-w', '*stealth_default_mappin.inkwidget')
    extracted = STEALTH_MAPPIN_WORK / STEALTH_MAPPIN_REL
    if not extracted.exists():
        raise SystemExit(f'missing extracted stealth mappin: {extracted}')
    S.run(S.CLI, 'convert', 'serialize', extracted, '-o', STEALTH_MAPPIN_WORK)
    json_path = STEALTH_MAPPIN_WORK / 'stealth_default_mappin.inkwidget.json'
    doc = json.loads(json_path.read_text(encoding='utf-8-sig'))
    doc['Header']['ArchiveFileName'] = ''

    rc = doc['Data']['RootChunk']
    deps = rc.setdefault('externalDependenciesForInternalItems', [])
    if not any(d.get('DepotPath', {}).get('$value') == HINTS_ATLAS for d in deps):
        deps.append({'DepotPath': depot(HINTS_ATLAS), 'Flags': 'Soft'})

    item = rc['libraryItems'][0]
    hid = _next_handle_id(doc)

    # 1. Patch CR2W `package` copy
    pkg_root = item['package']['Data']['File']['RootChunk']['rootWidget']
    pkg_children = pkg_root['Data']['children']['Data']['children']
    pkg_children[:] = [c for c in pkg_children if c.get('Data', {}).get('name', {}).get('$value') != 'vrFinisherHint']
    pkg_children.append(_build_hint_container(int(pkg_root['HandleId']), hid))

    # 2. Patch runtime `packageData` (RedPackage) copy — this is what RED4 instantiates in-game!
    pd_root = item['packageData']['Data']['Chunks'][0]['rootWidget']
    pd_children = pd_root['Data']['children']['Data']['children']
    pd_children[:] = [c for c in pd_children if c.get('Data', {}).get('name', {}).get('$value') != 'vrFinisherHint']
    pd_children.append(_build_hint_container(int(pd_root['HandleId']), hid + 16))

    STEALTH_MAPPIN_OUT_JSON.parent.mkdir(parents=True, exist_ok=True)
    STEALTH_MAPPIN_OUT_JSON.write_text(json.dumps(doc, indent=1) + '\n', encoding='utf-8', newline='\n')
    print(f'stealth mappin inkwidget patched (package + packageData): {STEALTH_MAPPIN_OUT_JSON} (hid={hid}, {hid + 16})')


# ---------------------------------------------------------------- Commands

def cmd_mesh():
    if WORK.exists():
        shutil.rmtree(WORK)
    WORK.mkdir(parents=True)
    tris = build_geometry(WORK / (NAME + '.glb'))
    shutil.copyfile(S.TEMPLATE_MESH, WORK / (NAME + '.mesh'))
    r = subprocess.run([str(S.CLI), 'import', str(WORK), '-o', str(WORK), '-k'], capture_output=True, text=True)
    if 'Imported 1/1 file(s)' not in r.stdout:
        print(r.stdout[-3000:], r.stderr[-2000:])
        raise SystemExit('finisher marker mesh import failed')
    S.run(S.CLI, 'convert', 'serialize', WORK, '-o', WORK, '-w', '*.mesh')
    doc = json.loads((WORK / (NAME + '.mesh.json')).read_text(encoding='utf-8-sig'))
    doc['Header']['ArchiveFileName'] = ''
    root = doc['Data']['RootChunk']
    order = chunk_order()
    infos = root['renderResourceBlob']['Data']['header']['renderChunkInfos']
    if len(infos) != len(order):
        raise SystemExit(f'{len(infos)} chunks, expected {len(order)} ({order})')

    kind_of = {g: (part, kind) for part, ps in parts().items() for g, kind in ps}
    mats = build_materials()
    names = list(mats)
    base = H.max_handle(doc) + 1
    root['appearances'] = [
        {
            'HandleId': str(base + i),
            'Data': {
                '$type': 'meshMeshAppearance',
                'name': cname(app),
                'tags': [],
                'chunkMaterials': [cname(mat_name(*kind_of[g], app)) for g in order],
            },
        }
        for i, app in enumerate(APPEARANCES)
    ]
    root['materialEntries'] = [
        {'$type': 'CMeshMaterialEntry', 'index': i, 'isLocalInstance': 0, 'name': cname(n)}
        for i, n in enumerate(names)
    ]
    root['externalMaterials'] = [
        {'DepotPath': depot(DEPOT + 'finisher_marker\\' + n + '.mi'), 'Flags': 'Default'}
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
    (RAW / (NAME + '.mesh.json')).write_text(json.dumps(doc, indent=1) + '\n', encoding='utf-8', newline='\n')

    if MATERIALS.exists():
        shutil.rmtree(MATERIALS)
    MATERIALS.mkdir(parents=True)
    for n, values in mats.items():
        (MATERIALS / (n + '.mi.json')).write_text(
            json.dumps(C.material_doc(values, MARKER_MATERIAL), indent=1) + '\n',
            encoding='utf-8',
            newline='\n',
        )
    print(f'finisher marker mesh: {len(order)} chunks {tris}, {len(mats)} materials')


def cmd_entity():
    # Clone the clean entMeshComponent template from vr_marker.ent.json (same minimal entity shell, zero widgets!)
    src = RAW / 'vr_marker.ent.json'
    e = json.loads(src.read_text(encoding='utf-8-sig'))
    root = e['Data']['RootChunk']
    template = next(c for c in root['components'] if c['$type'] == 'entMeshComponent')
    order = chunk_order()
    # Distinct component ID range well above vr_marker's IDs
    first_id = int(template['id']) + 100
    comps = []
    for k, (part, ps) in enumerate(parts().items()):
        c = copy.deepcopy(template)
        c['name'] = cname(part)
        c['id'] = str(first_id + k)
        c['mesh']['DepotPath'] = depot(DEPOT + NAME + '.mesh')
        c['meshAppearance'] = cname('off')
        c['visualScale'] = {'$type': 'Vector3', 'X': 1, 'Y': 1, 'Z': 1}
        c['isEnabled'] = 1
        c['autoHideDistance'] = AUTO_HIDE
        c['chunkMask'] = str(sum(1 << order.index(g) for g, _ in ps))
        comps.append(c)
    root['components'] = comps
    out = RAW / (NAME + '.ent.json')
    out.write_text(json.dumps(e, indent=1) + '\n', encoding='utf-8', newline='\n')
    print('finisher marker entity:', ', '.join(f"{c['name']['$value']} mask={c['chunkMask']}" for c in comps))


def cmd_pack():
    # Safely unbundle CURRENT mods/archive/cyberpunkvrport.archive so every existing asset (door panels, HUD hints, etc.) is preserved!
    if STAGE_PACK.exists():
        shutil.rmtree(STAGE_PACK)
    STAGE_PACK.mkdir(parents=True)
    S.run(S.CLI, 'unbundle', ARCHIVE, '-o', STAGE_PACK)

    ui_dir = STAGE_PACK / 'vrport/ui'
    mat_dir = ui_dir / 'finisher_marker'
    stale_hint_mat_dir = ui_dir / 'finisher_hint'
    ui_dir.mkdir(parents=True, exist_ok=True)
    # Remove any old 3D vr_finisher_hint assets from prior pack
    if stale_hint_mat_dir.exists():
        shutil.rmtree(stale_hint_mat_dir)
    for stale in (ui_dir / 'vr_finisher_hint.ent', ui_dir / 'vr_finisher_hint.mesh'):
        if stale.exists():
            stale.unlink()
    if mat_dir.exists():
        shutil.rmtree(mat_dir)
    mat_dir.mkdir(parents=True)

    S.run(S.CLI, 'convert', 'deserialize', RAW / (NAME + '.mesh.json'), '-o', ui_dir)
    S.run(S.CLI, 'convert', 'deserialize', RAW / (NAME + '.ent.json'), '-o', ui_dir)
    S.run(S.CLI, 'convert', 'deserialize', MATERIALS, '-o', mat_dir)

    stealth_out_dir = (STAGE_PACK / STEALTH_MAPPIN_REL).parent
    stealth_out_dir.mkdir(parents=True, exist_ok=True)
    S.run(S.CLI, 'convert', 'deserialize', STEALTH_MAPPIN_OUT_JSON, '-o', stealth_out_dir)
    stealth_bin = stealth_out_dir / 'stealth_default_mappin.inkwidget'
    if not stealth_bin.exists():
        raise SystemExit(f'FAILED to deserialize {STEALTH_MAPPIN_OUT_JSON} -> {stealth_bin}')
    print(f'deserialized finisher marker ({len(list(mat_dir.glob("*.mi")))} mats) + stealth_default_mappin.inkwidget ({stealth_bin.stat().st_size} bytes)')

    STAGE_OUT.mkdir(parents=True, exist_ok=True)
    S.run(S.CLI, 'pack', STAGE_PACK, '-o', STAGE_OUT)
    out_arc = STAGE_OUT / 'cyberpunkvrport.archive'
    for dest in (ARCHIVE, GAME_ARCHIVE):
        dest.parent.mkdir(parents=True, exist_ok=True)
        for attempt in range(20):
            try:
                shutil.copyfile(out_arc, dest)
                break
            except OSError:
                if attempt == 19:
                    raise
                time.sleep(0.5)
        print(f'deployed {dest} ({dest.stat().st_size} bytes)')


if __name__ == '__main__':
    steps = sys.argv[1:] or ['mesh', 'entity', 'stealth_mappin', 'pack']
    for step in steps:
        {
            'mesh': cmd_mesh,
            'entity': cmd_entity,
            'stealth_mappin': cmd_stealth_mappin,
            'pack': cmd_pack,
        }[step]()
