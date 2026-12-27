"""vertex_shaders.py -- what moves the vertices of every vertex shader of the game, for mode 6.

    py -3.13 -B tools/virtual_geometry/vertex_shaders.py [--list KIND]

An index list with fewer triangles is only as good as its measured error, and that is measured on the mesh as it is
stored: its positions, normals and joints. A shader that moves vertices by anything else (wind, a wave, a texture, the
dents of a car, the push of a garment) may tear or flatten what the measurement calls unchanged, and so may one that
bends them: an error stays what it was only under an affine map. This reads every DXIL vertex shader out of
engine/*.cache, follows SV_Position back to its inputs, and writes
rust/crates/cvr-render/src/virtual_geometry/lod/vertex_shaders.bin: 9 bytes a shader, sorted (FNV-1a 64 of the
container as single_pass_pipelines.rs hashes it, little-endian; the kind). A shader that is not in it is not trusted.
"""
import argparse
import collections
import re
import struct
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
GAME = Path(r'C:\Program Files (x86)\Steam\steamapps\common\Cyberpunk 2077\engine')
OUT = ROOT / 'rust/crates/cvr-render/src/virtual_geometry/lod/vertex_shaders.bin'
KINDS = ('plain', 'normal', 'garment', 'dents', 'pieces', 'moved')
# what the chain's error covers: the stored position, the instance's transform, the joints and their weights
MEASURED = re.compile(r'in:(POSITION0|INSTANCE_TRANSFORM\d|INSTANCE_SKINNING_DATA0|BLENDINDICES\d|BLENDWEIGHT\d)$|cb$|srv:bufferLoad$')


# the constants the positions of an unmoved mesh are made with: the views' (b1), the chunk's quantization and transform (b5),
# and the two that hide a whole draw (b0[31], b7[1]). The material's own (b4), the wounds of a body (b8) are not among them.
PLACED = re.compile(r'cb1\[|cb5\[|cb0\[31\]$|cb7\[1\]$')
CURVED = 99


def dxc():
    found = sorted(Path(r'C:\Program Files (x86)\Windows Kits\10\bin').glob('10.*/x64/dxc.exe'))
    if not found:
        raise SystemExit('no dxc.exe of a Windows SDK')
    return found[-1]


def fnv(data):
    h = 1469598103934665603
    for b in data:
        h = ((h ^ b) * 1099511628211) & 0xFFFFFFFFFFFFFFFF
    return h


def containers(data):
    """The DXIL vertex shaders of a cache file."""
    at = data.find(b'DXBC')
    while at >= 0:
        size, parts = struct.unpack_from('<II', data, at + 24) if at + 32 <= len(data) else (0, 0)
        kind = None
        if 64 <= size <= len(data) - at and 0 < parts <= 32:
            for offset in struct.unpack_from(f'<{parts}I', data, at + 32):
                if offset + 16 > size:
                    kind = None
                    break
                if data[at + offset:at + offset + 4] == b'DXIL':
                    kind = struct.unpack_from('<I', data, at + offset + 8)[0] >> 16
        if kind == 1:
            yield data[at:at + size]
        at = data.find(b'DXBC', at + (size if kind is not None else 4))


def signature(text, title, until):
    names = []
    for line in text.split(f'; {title} signature:')[1].split(until)[0].split('\n'):
        m = re.match(r'; (\S+)\s+(\d+)\s+[xyzw ]+?\s+\d+\s+\S+', line)
        if m and m[1] not in ('Name', '----'):
            names.append(m[1] + m[2])
    return names


def choices(text):
    """For every block with two ways into it: the conditions that decide which of them is taken."""
    into, condition, block = collections.defaultdict(set), {}, None
    for line in text.split('\n'):
        if re.match(r'define ', line):
            block = '%0'
        elif block and line.startswith('}'):
            break
        elif block and (m := re.match(r'; <label>:(\d+)|([\w.]+):', line)):
            block = '%' + (m[1] or m[2])
        elif block and (m := re.match(r'\s+(?:br|switch) (.*)', line)):
            if n := re.match(r'(?:i1|i32) (%[\w.]+),', m[1]):
                condition[block] = n[1]
            for target in re.findall(r'label (%[\w.]+)', m[1]):
                into[target].add(block)
    blocks = {'%0'} | set(into)
    over = {b: ({b} if b == '%0' else set(blocks)) for b in blocks}  # what every way to a block goes through
    changed = True
    while changed:
        changed = False
        for b in blocks - {'%0'}:
            new = set.intersection(*(over.get(q, set()) for q in into[b])) | {b}
            changed |= new != over[b]
            over[b] = new
    found = {}
    for b in blocks:
        if len(into[b]) < 2:
            continue
        above = max(over[b] - {b}, key=lambda d: len(over[d]))
        between, todo = {above}, list(into[b])
        while todo:
            q = todo.pop()
            if q not in between:
                between.add(q)
                todo += into[q]
        found[b] = [condition[q] for q in between if q in condition]
    return found


def sources(text):
    """What SV_Position is made from."""
    inputs = signature(text, 'Input', '; Output signature:')
    outputs = signature(text, 'Output', '\n\n')
    position = outputs.index('SV_Position0') if 'SV_Position0' in outputs else None
    defs, stores, todo, home, block = {}, collections.defaultdict(list), [], {}, '%0'
    for line in text.split('\n'):
        if m := re.match(r'; <label>:(\d+)|([\w.]+):', line):
            block = '%' + (m[1] or m[2])
        line = line.split(';')[0]
        if m := re.match(r'\s*(%[\w.]+) = (.*)', line):
            defs[m[1]] = m[2]
            home[m[1]] = block
        elif m := re.match(r'\s*store \S+ (\S+), \S+ (%[\w.]+)', line):
            stores[m[2]].append(m[1])
        elif (m := re.search(r'storeOutput\.\w+\(i32 5, i32 (\d+), i32 \d+, i8 \d+, \w+ (%[\w.]+)', line)) and int(m[1]) == position:
            todo.append(m[2])
    # an array's content: all that is ever stored to any element of it
    arrays = collections.defaultdict(list)
    for pointer, values in stores.items():
        m = re.search(r'getelementptr .*?\* (%[\w.]+),', defs.get(pointer, ''))
        arrays[m[1] if m else pointer] += values
    seen, found, chosen = set(), set(), choices(text)
    while todo:
        v = todo.pop()
        if v in seen or v not in defs:
            continue
        seen.add(v)
        e = defs[v]
        todo += [x for x in arrays.get(v, ()) if x.startswith('%')]
        if e.startswith('phi '):
            todo += chosen.get(home[v], ())
        if m := re.search(r'loadInput\.\w+\(i32 4, i32 (\d+)', e):
            found.add('in:' + inputs[int(m[1])])
            continue
        if 'createHandle' in e:
            continue
        if 'cbufferLoad' in e:
            found.add('cb')
        elif m := re.search(r'dx\.op\.((?:texture|buffer|rawBuffer|sample|cbuffer)\w*)', e):
            found.add('srv:' + m[1])
        elif re.search(r'dx\.op\.unary\.\w+\(i32 (12|13|14|15|16|17|18|19|20)\b', e):
            found.add('sin/cos')
        todo += [x for x in re.findall(r'%[\w.]+', e) if not x.startswith('%dx')]
    return found


def degree(text):
    """The degree SV_Position has in POSITION0 (above 1: not affine), and the constants it is made with."""
    inputs = signature(text, 'Input', '; Output signature:')
    outputs = signature(text, 'Output', '\n\n')
    if 'SV_Position0' not in outputs:
        return CURVED, set()
    position = outputs.index('SV_Position0')
    registers = {int(m[1]): m[2] for m in re.finditer(r'^; \S*\s+cbuffer\s+NA\s+NA\s+CB(\d+)\s+(cb\d+(?:,space\d+)?)', text, re.M)}
    defs, stores, home, block, results = {}, collections.defaultdict(list), {}, '%0', []
    for line in text.split('\n'):
        if m := re.match(r'; <label>:(\d+)|([\w.]+):', line):
            block = '%' + (m[1] or m[2])
        line = line.split(';')[0]
        if m := re.match(r'\s*(%[\w.]+) = (.*)', line):
            defs[m[1]], home[m[1]] = m[2].strip(), block
        elif m := re.match(r'\s*store \S+ (\S+), \S+ (%[\w.]+)', line):
            stores[m[2]].append(m[1])
        elif (m := re.search(r'storeOutput\.\w+\(i32 5, i32 (\d+), i32 \d+, i8 \d+, \w+ (\S+?)\)', line)) and int(m[1]) == position:
            results.append(m[2])
    element = r'getelementptr .*?\* (%[\w.]+),(.*)'
    arrays = collections.defaultdict(list)
    for pointer, values in stores.items():
        m = re.search(element, defs.get(pointer, ''))
        arrays[m[1] if m else pointer] += values
    chosen, known, used = choices(text), {}, set()

    def bent(values):
        return CURVED if most(values) else 0

    def most(values):
        return max(map(of, values), default=0)

    def of(v):
        if v not in defs:
            return 0
        if v not in known:
            known[v] = 0  # a loop's own value: its other ways in say what it is
            known[v] = make(v, defs[v])
        return known[v]

    def make(v, e):
        op, names = e.split()[0], re.findall(r'%[\w.]+', re.sub(r'%dx[\w.]*|%"[^"]*"', '', e))
        if m := re.search(r'loadInput\.\w+\(i32 4, i32 (\d+)', e):
            return int(inputs[int(m[1])] == 'POSITION0')
        if m := re.search(r'cbufferLoadLegacy\.\w+\(i32 59, %dx.types.Handle (%[\w.]+), i32 (\S+?)\)', e):
            handle = re.search(r'createHandle\(i32 57, i8 2, i32 (\d+)', defs[m[1]])
            used.add(f'{registers[int(handle[1])]}[{m[2] if m[2].isdigit() else "any"}]')
            return bent([m[2]])
        if m := re.search(r'dx\.op\.\w+\.?\w*\(i32 (\d+)(.*)\)', e):
            args = [a for a in re.findall(r'(?:float|half|double|i32|i16|i8|i1) (\S+?)(?:,|$)', m[2])]
            if m[1] in ('54', '55', '56'):  # dot2..4
                n = len(args) // 2
                return max(of(a) + of(b) for a, b in zip(args[:n], args[n:]))
            if m[1] in ('46', '47'):  # a * b + c
                return max(of(args[0]) + of(args[1]), of(args[2]))
            return bent(names)
        if op == 'phi':
            return bent(chosen.get(home[v], ())) or most(re.findall(r'\[ (\S+?), %', e))
        if op in ('fadd', 'fsub', 'extractvalue', 'extractelement', 'fpext', 'fptrunc', 'bitcast'):
            return most(names)
        if op in ('fmul', 'fdiv'):
            a, b = re.search(r'(\S+), (\S+)$', e).groups()
            return of(a) + of(b) if op == 'fmul' else bent([b]) or of(a)
        if op == 'select':
            condition, a, b = re.findall(r'(?:i1|float|half|double|i32) (\S+?)(?:,|$)', e)
            return bent([condition]) or most([a, b])
        if op == 'load':
            m = re.search(element, defs.get(names[-1], ''))
            at = bent(re.findall(r'%[\w.]+', m[2])) if m else 0
            return at or most(arrays.get(m[1] if m else names[-1], ()))
        if op in ('alloca', 'getelementptr'):
            return 0
        return bent(names)
    return most(results), used


def kind_of(found):
    rest = {x for x in found if not MEASURED.match(x)}
    if 'in:POSITION0' not in found:
        return 'moved'
    if not rest:
        return 'plain'
    moved = {x for x in rest if not re.match(r'curved$|cb', x)}
    if moved == {'in:NORMAL0'}:
        return 'normal'
    # as far as the vector stored with the vertex, times at most what the joints' spheres have room for: how much of it is
    # a texture's and the worn things' matter (b8, how many: b7), curved or not. Wounds look the same here: contracts.py
    # tells them by the techniques they are in
    if {x for x in rest if not re.match(r'curved$|cb7\[|cb8\[any\]$', x)} <= {'in:NORMAL0', 'in:EXTRA_DATA0', 'in:SV_VertexID0', 'srv:textureLoad'} and 'in:EXTRA_DATA0' in rest:
        return 'garment'
    if moved == {'in:VEHICLE_DMG_POS0'}:
        return 'dents'
    if moved == {'in:BONEINDEX0'}:
        return 'pieces'
    return 'moved'


def main():
    sys.setrecursionlimit(20000)
    ap = argparse.ArgumentParser()
    ap.add_argument('--list', choices=KINDS, help='print the shaders of this kind and what moves them; write nothing')
    a = ap.parse_args()
    shaders = {}
    for name in ('shader_final.cache', 'staticshader_final.cache'):
        shaders.update((code, None) for code in containers((GAME / name).read_bytes()))
    compiler = dxc()
    with tempfile.TemporaryDirectory() as folder, ThreadPoolExecutor(12) as pool:
        def read(item):
            i, code = item
            path = Path(folder) / f'{i}.dxil'
            path.write_bytes(code)
            text = subprocess.run([compiler, '-dumpbin', path], capture_output=True).stdout.decode('utf-8', 'replace').replace('\r\n', '\n')
            path.unlink()
            found = sources(text)
            power, constants = degree(text)
            found |= {'curved'} if power > 1 else set()
            return fnv(code), found | {c for c in constants if not PLACED.match(c)}
        table = dict(pool.map(read, enumerate(shaders)))
    count = collections.Counter()
    for h, found in sorted(table.items()):
        kind = kind_of(found)
        count[kind] += 1
        if a.list == kind:
            print(f'{h:016x}', *sorted(x for x in found if not MEASURED.match(x)))
    print(len(table), 'vertex shaders:', dict(count))
    if not a.list:
        OUT.write_bytes(b''.join(struct.pack('<QB', h, KINDS.index(kind_of(found))) for h, found in sorted(table.items())))
        print(OUT, OUT.stat().st_size, 'bytes')


if __name__ == '__main__':
    main()
