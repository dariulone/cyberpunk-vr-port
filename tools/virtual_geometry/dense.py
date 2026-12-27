"""dense.py -- real relief for the game's meshes: files of any number of triangles that the port draws in their place.

    session.py launch; then
    py -3.13 -B tools/virtual_geometry/dense.py look            # what is around the player: its meshes, dumped and named
    py -3.13 -B tools/virtual_geometry/dense.py make [--only WORD,WORD] [--triangles 3] [--most 40] [--megabytes 2000]
    py -3.13 -B tools/virtual_geometry/dense.py export WORD CHUNK FILE.obj    # a chunk, to be worked on in any program
    py -3.13 -B tools/virtual_geometry/dense.py import WORD CHUNK FILE.obj|.ply    # what became of it, or any model that lies there
    py -3.13 -B tools/virtual_geometry/dense.py list | clear    # what is installed; all of it taken away

`look` has the port write every mesh it reads back (vg_raw) and finds which files of the game's they are (loaded_meshes.py).
`make` takes from those files the materials (WolvenKit's cp77tools), and from these the normal map that was baked from the
model the mesh was made after; vg_giant (src/vg_relief.hpp) makes a surface of it. Only orchestration is done here.
A chunk is taken when its texture covers it and has a map; an edge is as long as the texture coordinates of the engine's
vertices allow (half floats: a 720th of what the texture covers), and at most `--triangles` millions are made of it."""
import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

import session

WORK = session.ROOT / 'build/vg-dense'
RAW, NAMES = WORK / 'raw', WORK / 'names.json'
PORT = session.vr_bench.PORT
INSTALLED = PORT / 'dense'
TOOL = session.ROOT / 'build/vg-tools/Release/vg_giant.exe'
WOLVENKIT = Path.home() / '.dotnet/tools/cp77tools.exe'
CONTENT = session.vr_bench.GAME / 'archive/pc/content'
PATHS = json.loads((WORK / 'paths.json').read_text()) if (WORK / 'paths.json').exists() else {}
MAPS = ('GlobalNormal', 'BakedNormal', 'NormalTexture', 'Normal', 'NormalMap', 'BaseNormal')
CHUNK = re.compile(r'chunk +(\d+): levels (\w+), +(\d+) triangles, +\d+ vertices, factory (\d+)(.*?), ([\d.]+) m2, (\d+) vertices at its ends, '
                   r'texture (-?[\d.]+)\.\.(-?[\d.]+) (-?[\d.]+)\.\.(-?[\d.]+), ([\d.]+) m a texture, box ([\d.]+) ([\d.]+) ([\d.]+)')


def look(a):
    import loaded_meshes
    g, s = session.game(), session.sim()
    dump = PORT / 'log/vg_raw'
    shutil.rmtree(dump, ignore_errors=True)
    mode, raw = 'CyberpunkVR_VirtualGeometryMode', 'CyberpunkVR_VirtualGeometryLodRaw'
    was = g.u32(mode)
    g.set32(mode, 0)
    time.sleep(12)  # (until what is known of every mesh is forgotten)
    g.set32(raw, 1)
    g.set32(mode, 7)
    for i in range(9):
        s.head(yaw=45 * i, pitch=-10)
        time.sleep(4)
    s.head()
    g.set32(raw, 0)
    files = {}
    for f in sorted(dump.glob('*.bin')):
        files.setdefault(int(f.name[:16], 16), f)
    print(len(files), 'meshes; their names are looked for (two minutes)', flush=True)
    names = loaded_meshes.find(g, sorted(files))
    g.set32(mode, was)
    shutil.rmtree(RAW, ignore_errors=True)
    RAW.mkdir(parents=True)
    known = {}
    for mesh, f in files.items():
        if mesh in names:
            shutil.copy(f, RAW / f'{names[mesh]}.bin')
            known[str(names[mesh])] = f.name
    shutil.rmtree(dump, ignore_errors=True)
    NAMES.write_text(json.dumps(known, indent=0))
    print(len(known), 'of them have one')


def kit(*command, whole=True):
    r = subprocess.run([str(WOLVENKIT), *map(str, command)], capture_output=True, text=True, errors='replace')
    if r.returncode and whole:
        raise SystemExit(r.stdout[-2000:] + r.stderr[-2000:])


def fnv(path):
    h = 0xCBF29CE484222325
    for b in path.lower().replace('/', '\\').encode():
        h = (h ^ b) * 0x100000001B3 & 0xFFFFFFFFFFFFFFFF
    return h


def fetch(hashes, to):
    """These files of the game's into a folder, by the hashes of their paths."""
    if not hashes:
        return
    to.mkdir(parents=True, exist_ok=True)
    (WORK / 'hashes.txt').write_text('\n'.join(map(str, sorted(hashes))))
    for archive in ('basegame_1_engine', 'basegame_3_nightcity', 'basegame_4_gamedata', 'basegame_4_appearance', 'memoryresident_1_general'):
        kit('unbundle', CONTENT / f'{archive}.archive', '-o', to, '--hash', WORK / 'hashes.txt', whole=False)  # (what is in another archive is an error to it)


def under(folder):
    """{hash of the path: the file} of what was fetched."""
    return {fnv(str(f.relative_to(folder))): f for f in folder.rglob('*') if f.is_file()}


def parsed(hashes, kind):
    """{hash: the file's root chunk}, fetched and made into JSON when it is not there yet."""
    files, texts = WORK / kind, WORK / (kind + '-json')
    texts.mkdir(parents=True, exist_ok=True)
    missing = {h for h in hashes if not (texts / f'{h}.json').exists()}
    if missing:
        shutil.rmtree(files, ignore_errors=True)
        fetch(missing, files)
        for h, f in under(files).items():
            if h in missing:
                PATHS[str(h)] = str(f.relative_to(files))
                shutil.move(f, files / f'{h}.{kind}')  # (cp77tools drops the folders)
        (WORK / 'paths.json').write_text(json.dumps(PATHS, indent=0))
        for d in [p for p in files.iterdir() if p.is_dir()]:
            shutil.rmtree(d)
        kit('convert', 'serialize', files, '-o', texts)
        for f in texts.glob(f'*.{kind}.json'):
            f.replace(texts / (f.name.split('.')[0] + '.json'))
        shutil.rmtree(files, ignore_errors=True)
    return {h: json.loads((texts / f'{h}.json').read_text(encoding='utf-8'))['Data']['RootChunk'] for h in hashes if (texts / f'{h}.json').exists()}


def value(v):
    return v['$value'] if isinstance(v, dict) and '$value' in v else v


def path_of(v):
    """The hash of what a reference is to; 0: nothing."""
    p = v.get('DepotPath', {}) if isinstance(v, dict) else {}
    return int(p['$value']) if p.get('$storage') == 'uint64' else fnv(p['$value']) if p.get('$value') else 0


def settings(instance):
    out = {}
    for v in instance.get('values') or []:
        out.update({k: x for k, x in v.items() if k != '$type'})
    return out


def materials(meshes):
    """{mesh: a function from a chunk to what its material says, its own things over those it is made from}."""
    wanted, own = set(), {}
    for h, m in meshes.items():
        local = (m.get('localMaterialBuffer') or {}).get('materials') or [i['Data'] for i in m.get('preloadLocalMaterialInstances') or [] if i]
        outer = [path_of(r) for r in (m.get('externalMaterials') or m.get('preloadExternalMaterials') or [])]
        entries = {value(e['name']): (e['isLocalInstance'], e['index']) for e in m.get('materialEntries') or []}
        look = m['appearances'][0]['Data'] if m.get('appearances') else {}
        chunks = []
        for name in map(value, look.get('chunkMaterials') or []):
            is_local, i = entries.get(name, (0, 1 << 30))
            chunks.append(('own', local[i]) if is_local and i < len(local) else ('file', outer[i]) if not is_local and i < len(outer) else None)
        own[h] = chunks
        wanted |= {path_of(c[1]['baseMaterial']) if c[0] == 'own' else c[1] for c in chunks if c}
    known = {}
    for _ in range(6):  # (instances of instances)
        new = parsed({w for w in wanted if w and w not in known}, 'mi')
        known.update(new)
        wanted = {path_of(i['baseMaterial']) for i in new.values() if i.get('$type') == 'CMaterialInstance'}
        if not new:
            break

    def of(h, chunk):
        c = own[h][chunk] if chunk < len(own[h]) else None
        chain, i = [], None if c is None else c[1] if c[0] == 'own' else known.get(c[1])
        while i is not None and len(chain) < 8 and i.get('$type') == 'CMaterialInstance':
            chain.append(settings(i))
            i = known.get(path_of(i['baseMaterial']))
        out = {}
        for s in reversed(chain):
            out.update(s)
        return out
    return of


def chunks_of(raw):
    out = subprocess.run([str(TOOL), 'mesh', str(raw)], capture_output=True, text=True).stdout.splitlines()
    for line in out[1:]:
        if m := CHUNK.match(line):
            n, levels, triangles, factory, more, area, _, *r = m.groups()
            u0, u1, v0, v1, density, *box = map(float, r)
            yield dict(chunk=int(n), levels=int(levels, 16), triangles=int(triangles), two_sided='two-sided' in more, area=float(area), low=min(u0, v0), high=max(u1, v1), density=density, box=box)


def make(a):
    names = {int(h): f for h, f in json.loads(NAMES.read_text()).items()}
    found = {}
    for h in names:
        good = [c for c in chunks_of(RAW / f'{h}.bin') if c['levels'] & 1 and c['triangles'] >= 500 and not c['two_sided'] and c['low'] > -1.01 and c['high'] < 2.01 and c['density'] > 0]
        # an edge as long as the coordinates allow, or as so many triangles do
        for c in good:
            # (halves of halves: what an edge comes to is between that and half of it)
            c['edge'] = max(c['density'] * max(1, abs(c['high'])) * 1000 / 720, 1.0, (2.6 * c['area'] / (.433 * a.triangles * 1e6)) ** .5 * 1000)
        if good := [c for c in good if c['edge'] <= a.edge]:
            found[h] = good
    print(len(names), 'meshes,', sum(map(len, found.values())), 'chunks whose own texture is fine enough', flush=True)
    meshes = parsed(set(found), 'mesh')
    of = materials(meshes)
    jobs = []
    for h, chunks in found.items():
        for c in chunks if h in meshes else ():
            s = of(h, c['chunk'])
            for name in MAPS:
                if (texture := path_of(s.get(name))) and texture:
                    scale = s.get(name + 'UVScale') or {}
                    jobs.append(dict(c, mesh=h, map=texture, parameter=name, repeat=(scale.get('X', 1) or 1, scale.get('Y', 1) or 1), strength=s.get(name + 'Intensity', 1)))
                    break
    print(len(jobs), 'of them have a normal map', flush=True)
    maps = WORK / 'maps'
    maps.mkdir(parents=True, exist_ok=True)
    if missing := {j['map'] for j in jobs if not (maps / f"{j['map']}.tga").exists()}:
        files = WORK / 'xbm'
        shutil.rmtree(files, ignore_errors=True)
        fetch(missing, files)
        for h, f in under(files).items():
            if h in missing:
                shutil.move(f, files / f'{h}.xbm')
        kit('export', files, '-o', maps, '--uext', 'tga', '--gamepath', session.vr_bench.GAME)
        for f in maps.rglob('*.tga'):
            if f.parent != maps:
                shutil.move(f, maps / f.name)
        shutil.rmtree(files, ignore_errors=True)
    path = lambda j: PATHS.get(str(j['mesh']), str(j['mesh'])).replace('\\', '/')  # noqa: E731
    if a.only:
        jobs = [j for j in jobs if any(w in path(j) for w in a.only.split(','))]
    INSTALLED.mkdir(exist_ok=True)
    made, there = 0, sum(f.stat().st_size for f in INSTALLED.glob('*.vgg'))
    # (the finest first: what is small is looked at from near by)
    for j in sorted(jobs, key=lambda j: j['edge']):
        out = INSTALLED / f"{Path(path(j)).stem}_{j['chunk']}.vgg"
        picture = maps / f"{j['map']}.tga"
        if out.exists() or not picture.exists():
            continue
        if made == a.most or there > a.megabytes << 20:
            break
        r = subprocess.run([str(TOOL), 'chunk', str(out), str(RAW / f"{j['mesh']}.bin"), str(j['chunk']), f"{j['edge']:.3f}", str(picture), str(a.depth), str(os.cpu_count() - 2), *map(str, j['repeat']), str(j['strength'])], capture_output=True, text=True)
        off = re.findall(r'turned ([\d.]+) degrees away from what the map says, ([\d.]+) without', r.stdout)
        size = re.search(r'([\d.]+) M triangles', r.stdout)
        if r.returncode or not size:
            print(Path(path(j)).stem, j['chunk'], (r.stderr or r.stdout)[-200:].strip())
            out.unlink(missing_ok=True)
            continue
        best = min(off, key=lambda o: float(o[0])) if off else ('?', '?')
        there, made = there + out.stat().st_size, made + 1
        heights = re.search(r'1 % (-?[\d.]+), 10 %.*?90 % (-?[\d.]+), 99 % (-?[\d.]+)', r.stdout)
        print(f"{Path(path(j)).stem[:44]:44} {j['chunk']:2} {j['parameter']:13} edge {j['edge']:4.1f} mm, {j['triangles']:5} -> {size[1]:>4} M, off the map by {best[0]} deg ({best[1]} before), heights {' .. '.join(heights.groups()) if heights else '?'} mm, {out.stat().st_size >> 20} MB", flush=True)
    print(made, 'made;', there >> 20, 'MB there')


def mesh_of(word):
    """The one mesh of what `look` found whose path has this word."""
    found = {h: p for h, p in PATHS.items() if word in p.replace('\\', '/') and (RAW / f'{h}.bin').exists()}
    exact = {h: p for h, p in found.items() if Path(p.replace('\\', '/')).stem == word}
    found = exact or found
    if len(found) != 1:
        raise SystemExit(f'{word}: ' + ('no such mesh; look first, then make' if not found else 'one of ' + ', '.join(sorted(found.values()))))
    return next(iter(found.items()))


def give(a):
    h, _ = mesh_of(a.word)
    raise SystemExit(subprocess.run([str(TOOL), 'export', str(RAW / f'{h}.bin'), str(a.chunk), a.file]).returncode)


def take(a):
    h, path = mesh_of(a.word)
    INSTALLED.mkdir(exist_ok=True)
    out = INSTALLED / f"{Path(path.replace(chr(92), '/')).stem}_{a.chunk}.vgg"
    new = out.with_suffix('.new')
    r = subprocess.run([str(TOOL), 'import', str(new), str(RAW / f'{h}.bin'), str(a.chunk), a.file, str(os.cpu_count() - 2)]).returncode
    if r:
        new.unlink(missing_ok=True)
        raise SystemExit(r)
    new.replace(out)  # (the running game has the old one open: then this fails, and the old one stays)
    print(out, '- the port reads it when the game starts')


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    s = p.add_subparsers(dest='what', required=True)
    s.add_parser('look').set_defaults(run=look)
    m = s.add_parser('make')
    m.add_argument('--only', help='words one of which is in the path')
    m.add_argument('--triangles', type=float, default=3, help='millions a chunk at most')
    m.add_argument('--edge', type=float, default=8, help='mm: whose edges would have to be longer is left as it is')
    m.add_argument('--depth', type=float, default=1)
    m.add_argument('--most', type=int, default=40)
    m.add_argument('--megabytes', type=int, default=2000)
    m.set_defaults(run=make)
    for name, run in (('export', give), ('import', take)):
        m = s.add_parser(name)
        m.add_argument('word')
        m.add_argument('chunk', type=int)
        m.add_argument('file')
        m.set_defaults(run=run)
    s.add_parser('list').set_defaults(run=lambda a: [print(f'{f.stat().st_size >> 20:5} MB {f.name}') for f in sorted(INSTALLED.glob('*.vgg'))])
    s.add_parser('clear').set_defaults(run=lambda a: [f.unlink() for f in INSTALLED.glob('*.vgg')])
    a = p.parse_args()
    a.run(a)


if __name__ == '__main__':
    main()
