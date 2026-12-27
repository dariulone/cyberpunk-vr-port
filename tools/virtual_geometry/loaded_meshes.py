"""loaded_meshes.py -- which of the game's files the meshes in its memory are (the game runs, nothing in it is changed).

    py -3.13 -B tools/virtual_geometry/loaded_meshes.py [MESH...]     all of them, or those (hex, as vg_raw's files are called)

A CMesh has the hash of its path at +0x30 and its CRenderMesh at +0x1F0 (externals/RED4ext.SDK). The class is found by its
name in the runtime types' own objects: every CMesh begins with the same table of functions, and it is the one most of the
objects that hold a CRenderMesh of vg_raw's begin with."""
import collections
import ctypes as c
import struct
import sys

import session

PATH, RENDERED = 0x30, 0x1F0
RAW = session.vr_bench.PORT / 'log/vg_raw'


class Region(c.Structure):
    _fields_ = [('base', c.c_ulonglong), ('allocation', c.c_ulonglong), ('allocated', c.c_uint), ('partition', c.c_ushort), ('size', c.c_ulonglong), ('state', c.c_uint), ('protect', c.c_uint), ('type', c.c_uint)]


def memory(handle):
    """The process' own pages that are read and written, 64 MB at most at a time."""
    k = c.WinDLL('kernel32', use_last_error=True)
    at, r = 0, Region()
    k.VirtualQueryEx.argtypes = [c.c_void_p, c.c_void_p, c.c_void_p, c.c_size_t]
    k.ReadProcessMemory.argtypes = [c.c_void_p, c.c_void_p, c.c_void_p, c.c_size_t, c.c_void_p]
    room = c.create_string_buffer(1 << 26)
    while k.VirtualQueryEx(handle, at, c.byref(r), c.sizeof(r)):
        # committed, private, cached (what is write-combined is the GPU's and slow to read)
        if r.state == 0x1000 and r.type == 0x20000 and r.protect == 4:
            for begin in range(r.base, r.base + r.size, 1 << 26):
                n, got = min(1 << 26, r.base + r.size - begin), c.c_size_t()
                if k.ReadProcessMemory(handle, begin, room, n, c.byref(got)) and got.value == n:
                    yield begin, memoryview(room)[:n]
        at = r.base + r.size


def places(view, word):
    """Where in it these 8 bytes are, on whole words."""
    all_, at = bytes(view), -1
    while (at := all_.find(word, at + 1)) >= 0:
        if at % 8 == 0:
            yield at


def find(g, known):
    """{CRenderMesh: hash of the path}; `known`: some of them, which say what a CMesh begins with."""
    word = lambda view, at: struct.unpack_from('<Q', view, at)[0]  # noqa: E731
    tables = collections.Counter()
    for _, view in memory(g.h):
        for mesh in known[:6]:
            for at in places(view, struct.pack('<Q', mesh)):
                if at >= RENDERED:
                    tables[word(view, at - RENDERED)] += 1
    table = next((t for t, n in tables.most_common(16) if 0x7FF000000000 < t < 0x7FFFFFFFFFFF), None)
    if table is None:
        raise SystemExit('nothing holds these meshes')
    out = {}
    for _, view in memory(g.h):
        for at in places(view, struct.pack('<Q', table)):
            if at + RENDERED + 8 <= len(view) and word(view, at + RENDERED):
                out[word(view, at + RENDERED)] = word(view, at + PATH)
    return out


def main():
    g = session.game()
    asked = [int(a, 16) for a in sys.argv[1:]]
    known = asked or sorted({int(p.name[:16], 16) for p in RAW.glob('*.bin')})
    for mesh, path in sorted(find(g, known).items()):
        if mesh in known:
            print(f'{mesh:016x} {path}')


if __name__ == '__main__':
    main()
