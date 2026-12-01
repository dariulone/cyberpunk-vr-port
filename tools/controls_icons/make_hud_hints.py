"""The HUD hints' atlas (vrport\\ui\\vr_hud_hints.inkatlas in the port's one archive, mods\\archive\\cyberpunkvrport.archive;
its own cpvr_hud_hints.archive until 0.2.6).

    make_hud_hints.py BASE_JSON_DIR OUT_DIR

BASE_JSON_DIR holds vr_hud_hints.xbm.json / .inkatlas.json as WolvenKit writes them from the archive in the repository
(the controls guide's sheet: Kenney's Meta Quest glyphs and the first "rest"). Two rows of 112-px cells are added below
the sheet with the glyphs the HUD's chord hints use, all of Kenney's Meta Quest family (Input Prompts, CC0) so they read
as one with the joysticks: a white shape with its letters cut out, premultiplied, so the HUD's tint colours it like the
glyph beside it:

    vr_rest_l / vr_rest_r   a Touch controller's thumbrest (Kenney has none): the grip's tall capsule (quest_grip_left's
                            outline) with the side's letter over "REST", each as large as fits (Bahnschrift Bold, the
                            word in its condensed cut) -- read at the HUD's size
    vr_grip_l / vr_grip_r   the grip: Kenney's own LG / RG (the sheet's lg / rg)
    vr_tri                  PSVR2's Triangle touch
    ls_left / ls_right      the left stick pushed left / right and left-right, in the sheet's own joystick style: the
    ls_horizontal           left stick's body (ls) with the arrows of the right stick's rs_left / rs_right /
                            rs_horizontal (the guide's sheet has them for the right stick only; the HUD's hints show the
                            left stick's directions when the D-pad's chord is mirrored)

The sheet grows from 560 to 784 rows; the old parts keep their pixels (their UVs scaled to the new height). OUT_DIR gets
both JSON files, for WolvenKit's json_to_cr2w; the two cooked files then go into the extracted tree of the one archive
(cp77tools unbundle, copy to vrport\\ui, cp77tools pack -- scripts\\sync_assets.ps1's rule: the whole tree, never a part)."""
import base64
import copy
import json
import pathlib
import sys
from PIL import Image, ImageChops, ImageDraw, ImageFont

CELL = 112
SCALE = 4
NEW_ROWS = 2


def font(px, variation='Bold'):
    """Bahnschrift (Windows' DIN-like face, as the HUD's own type) in its bold or bold condensed cut; Segoe UI Black or
    Arial Black without it."""
    try:
        f = ImageFont.truetype('bahnschrift.ttf', px)
        f.set_variation_by_name(variation)
        return f
    except (OSError, ValueError):
        pass
    for name in ('seguibl.ttf', 'ariblk.ttf', 'arialbd.ttf'):
        try:
            return ImageFont.truetype(name, px)
        except OSError:
            continue
    return ImageFont.load_default()


def cut_text(d, box, text, variation='Bold'):
    """The text cut out of the shape (drawn in 0), as large as fits the box, centred in it."""
    x0, y0, x1, y1 = box
    px, best = 8, None
    while True:
        f = font(px, variation)
        b = d.textbbox((0, 0), text, font=f)
        if b[2] - b[0] > x1 - x0 or b[3] - b[1] > y1 - y0:
            break
        best = (f, b)
        px += 2
    f, b = best
    tw, th = b[2] - b[0], b[3] - b[1]
    d.text(((x0 + x1 - tw) / 2 - b[0], (y0 + y1 - th) / 2 - b[1]), text, font=f, fill=0)


def rest_capsule(sheet, side):
    """The thumbrest: the outline of Kenney's grip glyph (the sheet's lg: a tall capsule), filled, with the side's
    letter over the word REST cut out of it."""
    # the capsule as large as LG's (its bounding box less its antialiased rim)
    x0, y0, x1, y1 = [v * SCALE for v in sheet('lg').getchannel('A').getbbox()]
    x0, y0, x1, y1 = x0 + 2 * SCALE, y0 + 2 * SCALE, x1 - 2 * SCALE, y1 - 2 * SCALE
    s = CELL * SCALE
    im = Image.new('L', (s, s), 0)
    d = ImageDraw.Draw(im)
    w, h = x1 - x0, y1 - y0
    d.rounded_rectangle([x0, y0, x1, y1], radius=w // 2, fill=255)
    cut_text(d, (x0 + w * 0.28, y0 + h * 0.14, x1 - w * 0.28, y0 + h * 0.46), side.upper())
    cut_text(d, (x0 + w * 0.12, y0 + h * 0.52, x1 - w * 0.12, y1 - h * 0.16), 'REST', 'Bold Condensed')
    return im.resize((CELL, CELL), Image.Resampling.LANCZOS)


def joystick_with_arrows(sheet, body, arrows, plain):
    """The right stick's arrow glyph `arrows` with the letter of the stick `body`: the joysticks are drawn alike at the
    same place in their cells and differ only in the letter cut into the stick's top, so the box where `plain` (the
    right stick's plain glyph) and `body` differ is taken from `body`, all else (rim, arrows, the gaps cut between
    them) from `arrows`."""
    def get(name):
        return sheet(name).getchannel('A')
    x0, y0, x1, y1 = ImageChops.difference(get(plain), get(body)).getbbox()
    box = (x0 - 2, y0 - 2, x1 + 2, y1 + 2)
    a = get(arrows).copy()
    a.paste(get(body).crop(box), box[:2])
    return a


def triangle():
    s = CELL * SCALE
    im = Image.new('L', (s, s), 0)
    d = ImageDraw.Draw(im)
    m = int(s * 0.08)
    d.ellipse([m, m, s - m, s - m], fill=255)
    c, r = s / 2, s * 0.26
    pts = [(c, c - r), (c + r * 0.87, c + r * 0.5), (c - r * 0.87, c + r * 0.5)]
    d.polygon(pts, fill=0)
    inner = [(c + (x - c) * 0.45, c + (y - c) * 0.45 + r * 0.05) for x, y in pts]
    d.polygon(inner, fill=255)
    return im.resize((CELL, CELL), Image.Resampling.LANCZOS)


# each drawn from nothing, or (the left stick's directions) from the sheet's own parts: sheet(name) is a part's cell
GLYPHS = [
    ('vr_rest_l', lambda sheet: rest_capsule(sheet, 'l')),
    ('vr_rest_r', lambda sheet: rest_capsule(sheet, 'r')),
    ('vr_grip_l', lambda sheet: sheet('lg').getchannel('A')),
    ('vr_grip_r', lambda sheet: sheet('rg').getchannel('A')),
    ('vr_tri', lambda sheet: triangle()),
    ('ls_left', lambda sheet: joystick_with_arrows(sheet, 'ls', 'rs_left', 'rs')),
    ('ls_right', lambda sheet: joystick_with_arrows(sheet, 'ls', 'rs_right', 'rs')),
    ('ls_horizontal', lambda sheet: joystick_with_arrows(sheet, 'ls', 'rs_horizontal', 'rs')),
]
ADDED = {name for name, _ in GLYPHS}


def main():
    base, out = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
    xbm = json.loads((base / 'vr_hud_hints.xbm.json').read_text(encoding='utf-8-sig'))
    ink = json.loads((base / 'vr_hud_hints.inkatlas.json').read_text(encoding='utf-8-sig'))
    root = xbm['Data']['RootChunk']
    w, h = root['width'], root['height']
    blob = root['renderTextureResource']['renderResourceBlobPC']['Data']
    raw = base64.b64decode(blob['textureData']['Bytes'])
    assert len(raw) == w * h * 4, (len(raw), w, h)
    # rows bottom up in the texture: the sheet as drawn (and as its UVs read it) is the flip
    old = Image.frombytes('RGBA', (w, h), raw).transpose(Image.Transpose.FLIP_TOP_BOTTOM)
    parts = ink['Data']['RootChunk']['slots']['Elements'][0]['parts']
    names = [p['partName']['$value'] for p in parts]
    # an earlier run's glyphs are drawn again, not added twice
    keep = [p for p in parts if p['partName']['$value'] not in ADDED]
    if len(keep) != len(parts):
        # the kept parts' UVs are of the grown sheet: made the cropped sheet's
        grown = h
        h = max(round(p['clippingRectInUVCoords']['Bottom'] * grown) for p in keep)
        old = old.crop((0, 0, w, h))
        for p in keep:
            uv = p['clippingRectInUVCoords']
            uv['Top'] = uv['Top'] * grown / h
            uv['Bottom'] = uv['Bottom'] * grown / h
        parts[:] = keep
    nh = h + NEW_ROWS * CELL
    sheet = Image.new('RGBA', (w, nh), (0, 0, 0, 0))
    sheet.paste(old, (0, 0))
    for p in parts:
        uv = p['clippingRectInUVCoords']
        uv['Top'] = uv['Top'] * h / nh
        uv['Bottom'] = uv['Bottom'] * h / nh
    cols = w // CELL
    template = copy.deepcopy(parts[0])
    uv_of = {p['partName']['$value']: p['clippingRectInUVCoords'] for p in parts}

    def cell(name):
        uv = uv_of[name]
        return old.crop((round(uv['Left'] * w), round(uv['Top'] * nh), round(uv['Right'] * w), round(uv['Bottom'] * nh)))
    for i, (name, draw) in enumerate(GLYPHS):
        x, y = (i % cols) * CELL, h + (i // cols) * CELL
        a = draw(cell)
        assert a.size == (CELL, CELL), (name, a.size)
        # premultiplied white: the colour is the coverage
        sheet.paste(Image.merge('RGBA', (a, a, a, a)), (x, y))
        p = copy.deepcopy(template)
        p['clippingRectInUVCoords'] = {'$type': 'RectF', 'Bottom': (y + CELL) / nh, 'Left': x / w, 'Right': (x + CELL) / w, 'Top': y / nh}
        p['partName'] = {'$type': 'CName', '$storage': 'string', '$value': name}
        parts.append(p)
    data = sheet.transpose(Image.Transpose.FLIP_TOP_BOTTOM).tobytes()
    blob['textureData']['Bytes'] = base64.b64encode(data).decode('ascii')
    root['height'] = nh
    hdr = blob['header']
    hdr['sizeInfo']['height'] = nh
    mip = hdr['mipMapInfo'][0]
    mip['layout']['rowPitch'] = w * 4
    mip['layout']['slicePitch'] = len(data)
    mip['placement']['size'] = len(data)
    hdr['textureInfo']['sliceSize'] = len(data)
    hdr['textureInfo']['textureDataSize'] = len(data)
    out.mkdir(parents=True, exist_ok=True)
    (out / 'vr_hud_hints.xbm.json').write_text(json.dumps(xbm), encoding='utf-8')
    (out / 'vr_hud_hints.inkatlas.json').write_text(json.dumps(ink, ensure_ascii=False, indent=1), encoding='utf-8')
    preview = Image.new('RGBA', sheet.size, (24, 34, 44, 255))
    preview.alpha_composite(sheet)
    preview.convert('RGB').save(out / 'hints_sheet.jpg', quality=92)
    print('sheet', w, 'x', nh, 'parts', len(parts), 'was', names[-3:])


main()
