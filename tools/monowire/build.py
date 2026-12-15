"""Add the Monowire meshes, wrist guide and contact effects to the port's single archive.

Requires Python 3.10+, numpy and the WolvenKit CLI. Writes only to a new output
directory. The game, its archives and the source tree are opened read-only.
"""
import argparse
import base64
import colorsys
import copy
import csv
import hashlib
import json
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile

import numpy as np


REL = Path('base/characters/cyberware/player/a0_002__monowire_whip')
FILES = [f'a0_002_wa__monowire_whip_whip1_{side}.mesh' for side in 'lr']
APPEARANCES = 'a0_002_wa__monowire_whip_cable.app'
RGB = ('Red', 'Green', 'Blue')


def check(ok, message):
    if not ok:
        raise ValueError(message)

def doc(folder, name):
    file, = folder.rglob(name + '.json')
    return json.loads(file.read_bytes())


def root(document):
    return document['Data']['RootChunk']


def params(material):
    return {k: v for value in material['values'] for k, v in value.items() if k != '$type'}


def local_materials(mesh):
    entries = mesh['materialEntries']
    mats = mesh['localMaterialBuffer']['materials']
    by_name = {e['name']['$value']: mats[e['index']] for e in entries if e['isLocalInstance']}
    check(len(by_name) == len(entries) == len(mats) == 14, 'Unexpected material layout')
    return by_name


def packed_materials(mesh):
    return [v['RootChunk'] for v in mesh['localMaterialBuffer']['rawData']['Data']['Files']]


def slots(mesh):
    slots = {}
    for entry in mesh['appearances']:
        a = entry['Data']
        material, = a['chunkMaterials']
        slots[a['name']['$value']] = material['$value']
    check(len(slots) == 14, 'Unexpected appearance layout')
    return slots


def native_color(material, parent):
    # Preserve authored per-hand RGB directly. Stock electric and chemical rely
    # on an HSV adjustment in the old spline shader. Bake that into the VR color
    # since the solid skinned shader has no spline or HSV stage.
    check(material['baseMaterial']['DepotPath']['$value'].endswith(r'\w_monowire.mi'),
          'Unexpected parent material')
    own = params(material)
    merged = params(parent) | own
    color = copy.deepcopy(merged['EmissiveColor'])
    mod = merged.get('HSVMod', {})
    dh, ds, dv = (mod.get(k, 0.) for k in 'XYZ')
    source = 'authored' if 'EmissiveColor' in own else 'inherited'
    if dh or ds or dv:
        h, s, v = colorsys.rgb_to_hsv(*(color[k] / 255. for k in RGB))
        rgb = colorsys.hsv_to_rgb((h + dh) % 1., max(0., min(1., s + ds)), max(0., min(1., v + dv)))
        color.update({k: round(255 * c) for k, c in zip(RGB, rgb)})
        source += ' + HSV'
    return color, source


def verify_appearances(app, meshes, base, parent, target):
    rows = []
    for wrapper in app['appearances']:
        item = wrapper['Data']
        label = item['name']['$value']
        row = [label]
        components = [c for c in item['components'] if 'mesh' in c]
        check(len(components) == 2, 'Unexpected wire components: ' + label)
        for file in FILES:
            component, = [c for c in components if c['mesh']['DepotPath']['$value'].endswith('\\' + file)]
            alias = component['meshAppearance']['$value']
            native_name = slots(base[file])[alias]
            color, how = native_color(local_materials(base[file])[native_name], parent)
            name = slots(meshes[file])[alias]
            actual = params(local_materials(meshes[file])[name])['EmissiveColor']
            check(actual == color and name == native_name, label + ' has an incorrect mapping')
            if label.count('_') == 2:
                check(how == 'authored', 'Unresolved cosmetic color: ' + label)
            row.extend([alias, '#' + ''.join(f'{actual[k]:02X}' for k in RGB), how])
        rows.append(row)
    check(len({row[0] for row in rows}) == len(rows) == 88, 'Expected 88 distinct equipped appearances')
    with target.open('w', encoding='utf8', newline='') as fp:
        output = csv.writer(fp)
        output.writerow(['appearance', 'leftSlot', 'leftRGB', 'leftSource', 'rightSlot', 'rightRGB', 'rightSource'])
        output.writerows(sorted(rows))
    return rows


# Pin octagonal rings to the 46 joints in five sections. Remove only the
# four bridging strips so the retracting mesh cannot draw across an opening.
def split_mesh(blob):
    h = blob['header']
    c, = h['renderChunkInfos']
    assert c['chunkVertices']['vertexLayout']['slotStrides']['Elements'][0] == 16
    assert c['chunkIndices']['pe'] == 'IBCT_IndexUShort' and c['chunkIndices']['teOffset'] == 0
    b = bytearray(base64.b64decode(blob['renderBuffer']['Bytes']))
    assert len(h['bonePositions']) == 46 and h['bonePositions'][45]['X'] == -5
    groups = []
    for i in range(c['numVertices']):
        pos = i * 16
        u = 22.5 * (1 - struct.unpack_from('<h', b, pos)[0] / 32767)
        lo, hi = (0, 11) if u < 11.5 else (12, 20) if u < 20.5 else (21, 28) if u < 28.5 else (29, 37) if u < 37.5 else (38, 45)
        groups.append(lo)
        v = max(lo, min(hi, int(u + 0.50001)))
        left = right = v
        weight = 0
        struct.pack_into('<h', b, pos, round((1 - v / 22.5) * 32767))
        b[pos + 8:pos + 16] = bytes([left, right, 0, 0, 255 - weight, weight, 0, 0])
    segments = {}
    counts = {0: 0, 12: 0, 21: 0, 29: 0, 38: 0}
    cuts = 0
    for p in range(h['indexBufferOffset'], h['indexBufferOffset'] + c['numIndices'] * 2, 6):
        i, j, k = struct.unpack_from('<3H', b, p)
        if groups[i] == groups[j] == groups[k]:
            counts[groups[i]] += 1
            joints = {b[16 * x + 8] for x in (i, j, k)}
            if len(joints) > 1:
                assert max(joints) - min(joints) == 1
                seg = min(joints)
                segments[seg] = segments.get(seg, 0) + 1
        else:
            struct.pack_into('<3H', b, p, i, i, i)
            cuts += 1
    assert min(counts.values()) > 500 and cuts == 64, (counts, cuts)
    assert set(segments) == set(range(45)) - {11, 20, 28, 37} and set(segments.values()) == {16}, segments
    blob['renderBuffer']['Bytes'] = base64.b64encode(b).decode()


def filament(mesh, parent):
    blob = mesh["renderResourceBlob"]["Data"]
    split_mesh(blob)
    for axis in "YZ":
        blob["header"]["quantizationScale"][axis] = .00130
        blob["header"]["quantizationOffset"][axis] = 0.
        mesh["boundingBox"]["Max"][axis] = .00131
        mesh["boundingBox"]["Min"][axis] = -.00131

    template = r"base\environment\decoration\lighting\industrial\spotlight\textures\emissive.mi"
    white = {"DepotPath": {"$type": "ResourcePath", "$storage": "string",
                           "$value": r"engine\textures\editor\white.xbm"}, "Flags": "Default"}
    for mat in local_materials(mesh).values():
        color, _ = native_color(mat, parent)
        mat["baseMaterial"]["DepotPath"]["$value"] = template
        mat["enableMask"] = 0
        mat["values"] = [{"$type": "Float", "EmissiveEV": 8.5},
                         {"$type": "Color", "EmissiveColor": color}]
        mat["values"] += [{"$type": "rRef:ITexture", key: white} for key in ("BaseColor", "Emissive")]

    # WolvenKit exposes each material twice. The packed CR2W must agree with the parsed copy.
    for source, embedded in zip(mesh["localMaterialBuffer"]["materials"], packed_materials(mesh), strict=True):
        embedded.update(copy.deepcopy(source))


def build_filament(w, run, output, pack):
    dest = pack / REL
    dest.mkdir(parents=True, exist_ok=True)
    for sub in ("edit", "cooked", "verify"):
        (w / sub).mkdir()
    parent = root(doc(w / "base-json", "w_monowire.mi"))
    app = root(doc(w / "base-json", APPEARANCES))
    base = {f: root(doc(w / "base-json", f)) for f in FILES}
    expected = {}
    for file in FILES:
        edited = doc(w / "base-json", file)
        mesh = root(edited)
        filament(mesh, parent)
        expected[file] = mesh["renderResourceBlob"]["Data"]["renderBuffer"]["Bytes"]
        (w / "edit" / (file + ".json")).write_text(json.dumps(edited), encoding="utf8")
    run("convert", "deserialize", w / "edit", "-o", w / "cooked")
    for file in FILES:
        shutil.copyfile(w / "cooked" / file, dest / file)
    run("convert", "serialize", w / "cooked", "-o", w / "verify")
    result = {}
    for file in FILES:
        mesh = result[file] = root(doc(w / "verify", file))
        check(mesh["boneRigMatrices"] == base[file]["boneRigMatrices"], "Bind poses changed")
        check(mesh["renderResourceBlob"]["Data"]["renderBuffer"]["Bytes"] == expected[file], "Geometry changed")
        check(packed_materials(mesh) == mesh["localMaterialBuffer"]["materials"], "Material copies differ")
        check(slots(mesh) == slots(base[file]), "Unexpected appearance mapping")
        for key, mat in local_materials(mesh).items():
            color, _ = native_color(local_materials(base[file])[key], parent)
            check(params(mat)["EmissiveColor"] == color and params(mat)["EmissiveEV"] == 8.5, "Color mismatch")
    rows = verify_appearances(app, result, base, parent, output / "Appearances.csv")
    print(f"Verified both filaments and {len(rows)} appearances")


def housing(w, run, pack, raw, root):
    """Transform the left housing submesh into the wrist frame and give it slight clearance."""
    blob = root['renderResourceBlob']['Data']
    h = blob['header']
    c = h['renderChunkInfos'][-1]
    b = base64.b64decode(blob['renderBuffer']['Bytes'])
    o = c['chunkVertices']['byteOffsets']['Elements']
    arr = np.frombuffer(b, dtype='u1', offset=o[0], count=c['numVertices'] * 24).reshape(-1, 24)
    xyz = lambda v: np.array([v[i] for i in 'XYZ'])
    xyz0 = arr[:, :6].copy().view('<i2') / 32767 * xyz(h['quantizationScale']) + xyz(h['quantizationOffset'])
    mat = root['boneRigMatrices'][16]
    R = np.array([xyz(mat[i]) for i in 'XYZ'])
    pos = xyz0 @ R + xyz(mat['W'])
    tri = np.frombuffer(b, dtype='<u2', offset=h['indexBufferOffset'] + c['chunkIndices']['teOffset'], count=c['numIndices']).reshape(-1, 3)
    assert root['boneNames'][16]['$value'] == 'l_Wrist_2_JNT'
    assert c['numVertices'] == 1110 and tri.shape == (2072, 3) and (tri.max() < 1110)
    assert np.linalg.det(R) > 0.999 and np.max(np.ptp(pos, axis=0)) < 0.16
    tpl = raw / 'reload_glow/bolt_arasaka_kenshin.mesh.json'
    doc = json.loads(tpl.read_bytes())
    dst = doc['Data']['RootChunk']
    blob = dst['renderResourceBlob']['Data']
    h = blob['header']
    chunk, = h['renderChunkInfos']
    assert chunk['vertexFactory'] == 2 and chunk['chunkVertices']['vertexLayout']['slotStrides']['Elements'][:4] == [8, 4, 8, 8]
    n = len(pos)
    pos = pos * np.array([1.003, 1.016, 1.018])
    lo, hi = (pos.min(0), pos.max(0))
    offset = (lo + hi) / 2
    scale = (hi - lo) / 2
    for i, key in enumerate('XYZ'):
        for obj, val in [(dst['boundingBox']['Min'], lo), (dst['boundingBox']['Max'], hi), (h['quantizationOffset'], offset), (h['quantizationScale'], scale)]:
            obj[key] = float(val[i])
    packed = np.full((n, 4), 32767, dtype='<i2')
    packed[:, :3] = np.rint((pos - offset) / scale * 32767)
    assert np.max(np.abs(packed[:, :3] / 32767 * scale + offset - pos)) < 3e-06
    norm = np.frombuffer(b, dtype='<u4', offset=o[2], count=n * 2)
    xyz = np.column_stack([norm >> i & 1023 for i in [0, 10, 20]]) / 511.5 - 1
    new = np.rint(np.clip((xyz @ R + 1) * 511.5, 0, 1023)).astype('<u4')
    vectors = norm & 3221225472 | new[:, 0] | new[:, 1] << 10 | new[:, 2] << 20
    buf = bytearray()
    for i, data in enumerate([packed.tobytes(), b[o[1]:o[1] + 4 * n], vectors.tobytes(), b[o[3]:o[3] + 8 * n]]):
        chunk['chunkVertices']['byteOffsets']['Elements'][i] = len(buf)
        buf.extend(data)
        buf.extend(bytes(-len(buf) % 16))
    chunk['numVertices'] = n
    chunk['numIndices'] = tri.size
    h['indexBufferOffset'] = h['vertexBufferSize'] = len(buf)
    h['indexBufferSize'] = tri.nbytes
    buf.extend(tri.tobytes())
    blob['renderBuffer']['Bytes'] = base64.b64encode(buf).decode()
    rel = Path('vrport/reload_glow')
    name = 'monowire_housing.mesh'
    for folder in [pack / rel, w / 'edit', w / 'raw', w / 'verify']:
        folder.mkdir(parents=True, exist_ok=True)
    (w / 'edit' / (name + '.json')).write_text(json.dumps(doc), encoding='utf8')
    run('convert', 'deserialize', w / 'edit', '-o', w / 'raw')
    shutil.copyfile(w / 'raw' / name, pack / rel / name)
    run('convert', 'serialize', w / 'raw', '-o', w / 'verify')
    check = json.loads((w / 'verify' / (name + '.json')).read_bytes())['Data']['RootChunk']
    assert check['renderResourceBlob']['Data']['renderBuffer']['Bytes'] == blob['renderBuffer']['Bytes']
    assert [x['Data'] for x in check['appearances']] == [x['Data'] for x in dst['appearances']] and check['externalMaterials'] == dst['externalMaterials']


def heat(w, run, pack, raw):
    """Generate a tapered strip, five cooling appearances and four surface-specific entities."""
    rel = Path('vrport/fx')
    for folder in [pack / rel, w / 'edit', w / 'raw', w / 'verify']:
        folder.mkdir(parents=True, exist_ok=True)

    def load(name):
        return json.loads((raw / name).read_bytes())

    def cname(n):
        return {'$type': 'CName', '$storage': 'string', '$value': n}

    def path(p):
        return {'$type': 'ResourcePath', '$storage': 'string', '$value': 'vrport\\fx\\' + p}

    def put(name, doc):
        doc['Header']['ArchiveFileName'] = 'vrport\\fx\\' + name
        (w / 'edit' / (name + '.json')).write_text(json.dumps(doc), encoding='utf8')
    doc = load('reload_glow/bolt_arasaka_kenshin.mesh.json')
    mesh = doc['Data']['RootChunk']
    blob = mesh['renderResourceBlob']['Data']
    h = blob['header']
    chunk, = h['renderChunkInfos']
    assert chunk['vertexFactory'] == 2 and chunk['chunkVertices']['vertexLayout']['slotStrides']['Elements'][:4] == [8, 4, 8, 8]
    stations = [(-1.0, 0.06, 0.0), (-0.86, 0.57, -0.03), (-0.58, 0.76, 0.05), (-0.31, 0.91, -0.06), (-0.08, 0.96, 0.04), (0.11, 0.84, 0.05), (0.26, 0.86, -0.07), (0.49, 0.65, -0.04), (0.77, 0.43, 0.01), (1.0, 0.04, 0.0)]
    pos = bytearray()
    uv = bytearray()
    nt = bytearray()
    color = bytearray()
    tri = bytearray()
    for i, (x, width, bias) in enumerate(stations):
        for sign in (-1, 1):
            pos += struct.pack('<4h', round(x * 32767), round((width * sign + bias) * 32000), 0, 32767)
            uv += struct.pack('<ee', x * 0.5 + 0.5, float(sign == 1))
            nt += struct.pack('<II', 512 | 512 << 10 | 1023 << 20, 1023 | 512 << 10 | 512 << 20 | 3 << 30)
            color += struct.pack('<Iee', 4294967295, x * 0.5 + 0.5, float(sign == 1))
        if i:
            j = (i - 1) * 2
            for a, b, c in [(j, j + 2, j + 1), (j + 1, j + 2, j + 3)]:
                tri += struct.pack('<6H', a, b, c, a, c, b)
    for k, dim in zip('XYZ', (0.096, 0.0027, 0.001)):
        mesh['boundingBox']['Min'][k] = -dim
        mesh['boundingBox']['Max'][k] = dim
        h['quantizationOffset'][k] = 0.0
        h['quantizationScale'][k] = dim
    buf = bytearray()
    for i, data in enumerate((pos, uv, nt, color)):
        chunk['chunkVertices']['byteOffsets']['Elements'][i] = len(buf)
        buf += data
        buf += bytes(-len(buf) % 16)
    chunk['numVertices'] = len(stations) * 2
    chunk['numIndices'] = len(tri) // 2
    h['indexBufferOffset'] = h['vertexBufferSize'] = len(buf)
    h['indexBufferSize'] = len(tri)
    buf += tri
    blob['renderBuffer']['Bytes'] = base64.b64encode(buf).decode()
    apps = mesh['appearances']
    app = copy.deepcopy(apps[0])
    apps.clear()
    mesh['externalMaterials'] = []
    mesh['materialEntries'] = []
    for i, (name, ev, r, g, b) in enumerate([('hot', 4.6, 255, 158, 49), ('warm', 3.3, 247, 106, 28), ('ember', 1.8, 194, 61, 17), ('cool', 0.0, 116, 37, 8), ('ash', -5.0, 32, 12, 4)]):
        mat = load('fx/mark_core.mi.json')
        values = mat['Data']['RootChunk']['values']
        base = next((q['BaseColorScale'] for q in values if 'BaseColorScale' in q))
        base.update(X=0.036, Y=0.016, Z=0.009)
        values.extend([{'$type': 'rRef:ITexture', 'Emissive': copy.deepcopy(values[0]['BaseColor'])}, {'$type': 'Float', 'EmissiveEV': ev}, {'$type': 'Color', 'EmissiveColor': {'$type': 'Color', 'Red': r, 'Green': g, 'Blue': b, 'Alpha': 255}}])
        asset = 'vr_wire_' + name + '.mi'
        put(asset, mat)
        mesh['externalMaterials'].append({'DepotPath': path(asset), 'Flags': 'Default'})
        mesh['materialEntries'].append({'$type': 'CMeshMaterialEntry', 'index': i, 'isLocalInstance': 0, 'name': cname(name)})
        look = copy.deepcopy(app)
        look['HandleId'] = str(4 + i)
        look['Data']['name'] = cname(name)
        look['Data']['chunkMaterials'] = [cname(name)]
        apps.append(look)
    put('vr_wire_heat.mesh', doc)
    # Keep the factor in sync with LONG_SCALE in cvr-rig/src/wire_heat.rs.
    variants = {'metal': ('hot', 1., 1.), 'stone': ('warm', .64, .8),
                'metal_long': ('hot', 1.65, 1.), 'stone_long': ('warm', .64 * 1.65, .8)}
    for name, (look, length, width) in variants.items():
        ent = load('fx/vr_blade_surface_mark.ent.json')
        d = ent['Data']['RootChunk']
        for group in [d['components'], d['compiledData']['Data']['Chunks']]:
            c = group[-1]
            c['mesh']['DepotPath'] = path('vr_wire_heat.mesh')
            c['name'] = cname('vrWireHeat')
            c['chunkMask'] = '1'
            c['isEnabled'] = 1
            c['meshAppearance'] = cname(look)
            c['visualScale'].update(X=length, Y=width)
        put('vr_wire_' + name + '.ent', ent)
    run('convert', 'deserialize', w / 'edit', '-o', w / 'raw')
    for f in (w / 'raw').iterdir():
        shutil.copy2(f, pack / rel / f.name)
    assert len(list((w / 'raw').iterdir())) == 6 + len(variants)
    run('convert', 'serialize', w / 'raw', '-o', w / 'verify')
    for f in (w / 'raw').iterdir():
        check = json.loads(next((w / 'verify').rglob(f.name + '.json')).read_bytes())['Data']['RootChunk']
        if f.suffix == '.mesh':
            assert check['renderResourceBlob']['Data']['renderBuffer']['Bytes'] == blob['renderBuffer']['Bytes']
            assert [x['Data'] for x in check['appearances']] == [x['Data'] for x in apps]
            assert check['externalMaterials'] == mesh['externalMaterials']
        if f.suffix == '.ent':
            look, length, width = variants[f.stem.removeprefix('vr_wire_')]
            for c in [check['components'][-1], check['compiledData']['Data']['Chunks'][-1]]:
                assert c['name']['$value'] == 'vrWireHeat' and c['isEnabled'] == 1
                assert c['mesh']['DepotPath'] == path('vr_wire_heat.mesh')
                assert c['meshAppearance'] == cname(look)
                assert abs(c['visualScale']['X'] - length) < 1e-5
                assert abs(c['visualScale']['Y'] - width) < 1e-5
        if f.suffix == '.mi':
            assert any(('EmissiveEV' in v for v in check['values']))

def inventory(folder):
    return {f.relative_to(folder): hashlib.sha256(f.read_bytes()).digest()
            for f in folder.rglob("*") if f.is_file()}


def pack_and_check(w, run, original, additions, output):
    # The complete archive is distributed separately from the source checkout.
    # Preserve all its resources, including hashed paths unknown to WolvenKit.
    pack = w / "cyberpunkvrport"
    pack.mkdir()
    run("extract", original, "-o", pack)
    before = inventory(pack)
    check(REL / "w_monowire.mi" in before, "Expected the port's Monowire material in the source archive")
    assets = inventory(additions)
    check(len(assets) == 13, "Incomplete Monowire assets")
    shutil.copytree(additions, pack, dirs_exist_ok=True)
    run("pack", pack, "-o", output)
    merged = output / "cyberpunkvrport.archive"
    verify = w / "extracted"
    verify.mkdir()
    run("extract", merged, "-o", verify)
    actual = inventory(verify)
    expected = before | assets
    if actual != expected:
        differing = (k for k in expected.keys() | actual.keys() if expected.get(k) != actual.get(k))
        raise RuntimeError(f"Archive verification failed at {next(differing)}")
    print(f"Verified {len(assets)} Monowire resources in {len(actual)} total entries")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    source = Path(__file__).resolve().parents[2]
    parser.add_argument("--archive", type=Path, default=source / "mods/archive/cyberpunkvrport.archive",
                        help="Base archive from the port release or an existing build")
    for name in ("game", "wolvenkit", "output"):
        parser.add_argument("--" + name, required=True, type=Path)
    args = parser.parse_args()
    if not __debug__:
        parser.error("Use normal Python mode so geometry assertions run")
    if args.output.exists():
        parser.error("Choose a new output directory")
    if not args.archive.is_file():
        parser.error("Pass --archive with the port release archive")
    raw = source / "mods/archive/source/raw/vrport"
    content = args.game / "archive/pc/content/basegame_4_appearance.archive"

    def run(*cmd):
        p = subprocess.run([args.wolvenkit, *cmd], stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        if p.returncode:
            raise RuntimeError(p.stdout[-1800:].decode(errors="replace"))

    args.output.parent.mkdir(exist_ok=True, parents=True)
    with tempfile.TemporaryDirectory(dir=args.output.parent) as temp:
        w = Path(temp)
        output = w / "result"
        for name in ("stock", "base-json", "result"):
            (w / name).mkdir()
        pattern = r"(?i)\\(w_monowire\.mi|a0_002_wa__monowire_whip_(whip1_[lr]\.mesh|l\.mesh|cable\.app))$"
        run("extract", content, "-r", pattern, "-o", w / "stock")
        run("convert", "serialize", w / "stock/base", "-o", w / "base-json")
        additions = w / "monowire"
        build_filament(w, run, output, additions)
        shell = root(doc(w / "base-json", "a0_002_wa__monowire_whip_l.mesh"))
        housing(w / "housing", run, additions, raw, shell)
        heat(w / "heat", run, additions, raw)
        pack_and_check(w, run, args.archive, additions, output)
        output.rename(args.output)


if __name__ == "__main__":
    main()
