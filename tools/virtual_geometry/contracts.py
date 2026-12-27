"""contracts.py -- what may be done with a mesh in ALL its passes, for mode 6.

    py -3.13 -B tools/virtual_geometry/contracts.py [--list]

A mesh is drawn by several passes (depth, G-buffer, velocity, highlights, shadows), each with a vertex shader of its own.
Fewer triangles in one pass and the engine's in another do not fit together, so before the first pass it has to be known
what every one of them does. engine/shader_final.cache knows: it holds every technique of every material template for
every vertex factory, which is all the engine can bind. For each (template, factory, dismembered or not) this writes the least
any of its vertex shaders allows: 0 the engine's own draws, 1 only leaving out what no eye sees, 2 levels.

rust/crates/cvr-render/src/virtual_geometry/lod/contracts.bin: 6 bytes a pair, sorted: the template's key (u32,
little-endian: the engine has it at +296 of the material and looks its techniques up by it), the factory (+64 when
dismembered: the engine asks for all of a mesh's passes with the same flags), the verdict.
What is not in it is not trusted. Run vertex_shaders.py first.
"""
import argparse
import collections
import re
import struct

from vertex_shaders import GAME, KINDS, OUT as SHADERS, fnv

OUT = SHADERS.with_name('contracts.bin')
VERDICTS = ('stock', 'hide', 'levels')
# the engine's numbers of the vertex factories: proven by the hash of every technique below
FACTORIES = {name: i for i, name in enumerate((
    None, 'Terrain', 'MeshStatic', 'MeshSkinned', 'MeshExtSkinned', 'GarmentMeshSkinned', 'GarmentMeshExtSkinned',
    'MeshSpeedTree', 'ParticleBilboard', 'ParticleParallel', 'ParticleMotionBlur', 'ParticleSphereAligned',
    'ParticleVerticalFixed', 'ParticleTrail', 'ParticleFacingTrail', 'ParticleScreen', 'ParticleBeam',
    'ParticleFacingBeam', 'Decal', 'Debug', 'DrawBuffer', 'Fullscreen', 'MeshSkinnedVehicle', 'MeshStaticVehicle',
    'MeshProcedural', 'MeshDestructible', 'MeshDestructibleSkinned', 'MeshSkinnedLightBlockers',
    'MeshExtSkinnedLightBlockers', 'GarmentMeshSkinnedLightBlockers', 'GarmentMeshExtSkinnedLightBlockers',
    'MeshSkinnedSingleBone', 'MeshProxy', 'MeshWindowProxy'))}
FLAGS = {'': 0, 'Discarded': 1, 'PreSkinned': 2, 'Dismembered': 4}
NAME = re.compile(r"(.*) CompiledTechnique \[Index: (\d+), Pass '([^']*)', PassIndex: (\d+), Fallback: (\d+), "
                  r"RenderStageContext: \[ID: (\d+), VF: (\w+)(.*)\]")


def technique_hash(factory, flags, index, stage, number):
    """sub_1435288E0: the low half of the cache's key."""
    prime, mask = 16777619, 0xFFFFFFFF
    word = flags & 4 | 2 * (flags & 1) | flags >> 1 & 1 | 8 * factory
    h = prime * (word & 255 ^ 0x811C9DC5) & mask
    h = 1055306571 * (h ^ word >> 8) & mask
    for b in struct.pack('<I', index) + stage.encode():
        h = prime * (h ^ b) & mask
    return prime * (h ^ number) & mask


def techniques(data):
    """(template's key, its name, factory, vertex shader's FNV) of every technique of a cache file."""
    begin, end = struct.unpack_from('<QQ', data, len(data) - 40)
    shaders, at = {}, 0
    while at < begin:
        key, _, size = struct.unpack_from('<QQI', data, at)
        assert data[at + 20:at + 24] == b'DXBC', hex(at)
        shaders[key] = (at + 20, size)
        at += 20 + size
    hashes = {}
    while at < end:
        technique, template = struct.unpack_from('<II', data, at)
        length, q = data[at + 8] & 0x3F, at + 9
        if data[at + 8] & 0x40:
            length |= (data[q] & 0x7F) << 6
            q += 1
        name = data[q:q + length].decode('latin1')
        q += length
        again, vertex, *_, last = struct.unpack_from('<IQQQQQI', data, q)
        assert (again, last) == (technique, template), name
        q += 48
        for _ in range(2):
            q += 4 + 8 * struct.unpack_from('<I', data, q)[0]
        m = NAME.fullmatch(name)
        assert m, name
        flags = sum(FLAGS[f] for f in m[8].strip('; ').split('; '))
        found = {technique_hash(FACTORIES[m[7]], flags, int(m[2]), m[3], n) for n in {int(m[4]), int(m[5])}}
        assert technique in found, f'{name}: {technique:08x} is not {[f"{h:08x}" for h in found]}'
        if vertex and vertex not in hashes:
            start, size = shaders[vertex]
            hashes[vertex] = fnv(data[start:start + size])
        yield template, m[1], FACTORIES[m[7]] | (flags & 4) << 4, hashes.get(vertex)
        at = q
    assert at == end


def verdict(kinds):
    if kinds <= {'plain'}:
        return 2
    return int(kinds <= {'plain', 'garment'})


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--list', action='store_true', help='print every pair; write nothing')
    a = ap.parse_args()
    table = SHADERS.read_bytes()
    kind = {struct.unpack_from('<Q', table, i)[0]: KINDS[table[i + 8]] for i in range(0, len(table), 9)}
    pairs, names, found = collections.defaultdict(set), {}, list(techniques((GAME / 'shader_final.cache').read_bytes()))
    whole = {shader for _, _, factory, shader in found if not factory & 64}
    for template, name, factory, shader in found:
        assert names.setdefault(template, name) == name, name
        # a shader only the dismembered have cuts them open
        pairs[template, factory].add('wounds' if factory & 64 and shader not in whole else kind.get(shader, 'unknown'))
    if a.list:
        numbers = {i: n for n, i in FACTORIES.items()}
        for (template, factory), kinds in sorted(pairs.items()):
            print(f'{template:08x} {VERDICTS[verdict(kinds)]:6} {numbers[factory & 63]:34} {"wounds" if factory & 64 else "":6} {names[template]:48}', *sorted(kinds))
        return
    OUT.write_bytes(b''.join(struct.pack('<IBB', t, f, verdict(k)) for (t, f), k in sorted(pairs.items())))
    print(len(found), 'techniques,', len(names), 'templates,', len(pairs), 'pairs:', dict(collections.Counter(VERDICTS[verdict(k)] for k in pairs.values())))
    print(OUT, OUT.stat().st_size, 'bytes')


if __name__ == '__main__':
    main()
