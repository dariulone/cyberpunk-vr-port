"""il2cpp_names_v39_elf.py: names, code addresses and field offsets of an Android IL2CPP game (global-metadata.dat
version 39, Unity 6000.x; an ARM64 libil2cpp.so), without running anything of the game's.

Writes OUT/methods.tsv (image, namespace, type, method, parameter names, VA or -), OUT/fields.tsv (image, namespace,
type, field, field type index, offset or -) and OUT/types.tsv (image, namespace, type, parent namespace.type).

Method addresses come from each image's Il2CppCodeGenModule: the data record whose first pointer (an
R_AARCH64_RELATIVE relocation's addend) is the image's name string, then {methodPointerCount, methodPointers}; a
method's pointer is methodPointers[rid - 1]. Field offsets come from Il2CppMetadataRegistration.fieldOffsets, found as
the record {N, ptr, N, ptr} with N the number of type definitions (fieldOffsetsCount, typeDefinitionsSizesCount).

usage: py -3.13 -I il2cpp_names_v39_elf.py libil2cpp.so global-metadata.dat OUT [image ...]
"""
import os
import struct
import sys

R_AARCH64_RELATIVE = 1027


class Elf:
    def __init__(self, path):
        self.data = open(path, 'rb').read()
        d = self.data
        phoff = struct.unpack_from('<Q', d, 0x20)[0]
        phentsize, phnum = struct.unpack_from('<HH', d, 0x36)
        self.loads = []
        for i in range(phnum):
            p_type, flags, off, vaddr, paddr, filesz, memsz, align = struct.unpack_from('<IIQQQQQQ', d, phoff + i * phentsize)
            if p_type == 1:
                self.loads.append((vaddr, off, filesz, memsz))
        shoff = struct.unpack_from('<Q', d, 0x28)[0]
        shentsize, shnum, shstrndx = struct.unpack_from('<HHH', d, 0x3a)
        secs = [struct.unpack_from('<IIQQQQIIQQ', d, shoff + i * shentsize) for i in range(shnum)]
        names = secs[shstrndx][4]
        self.sections = {}
        for s in secs:
            name = d[names + s[0]:d.index(0, names + s[0])].decode()
            self.sections[name] = (s[3], s[4], s[5])  # addr, offset, size
        # relocations: place -> addend (RELATIVE only; enough for the metadata's pointers)
        self.rel = {}
        _, off, size = self.sections['.rela.dyn']
        for r_offset, r_info, r_addend in struct.iter_unpack('<QQq', d[off:off + size]):
            if r_info & 0xffffffff == R_AARCH64_RELATIVE:
                self.rel[r_offset] = r_addend

    def off(self, va):
        for vaddr, off, filesz, memsz in self.loads:
            if vaddr <= va < vaddr + filesz:
                return off + va - vaddr
        return None

    def ptr(self, va):
        if va in self.rel:
            return self.rel[va]
        o = self.off(va)
        return None if o is None else struct.unpack_from('<Q', self.data, o)[0]

    def u32(self, va):
        o = self.off(va)
        return None if o is None else struct.unpack_from('<I', self.data, o)[0]

    def i32(self, va):
        o = self.off(va)
        return None if o is None else struct.unpack_from('<i', self.data, o)[0]

    def find_string(self, text):
        needle = b'\0' + text.encode() + b'\0'
        _, off, size = self.sections['.rodata']
        at = self.data.find(needle, off, off + size)
        if at < 0:
            return None
        addr, roff, _ = self.sections['.rodata']
        return addr + at + 1 - roff


class Meta:
    SECTIONS = ['stringLiteral', 'stringLiteralData', 'string', 'events', 'properties', 'methods',
                'parameterDefaultValues', 'fieldDefaultValues', 'fieldAndParameterDefaultValueData',
                'fieldMarshaledSizes', 'parameters', 'fields', 'genericParameters', 'genericParameterConstraints',
                'genericContainers', 'nestedTypes', 'interfaces', 'vtableMethods', 'interfaceOffsets',
                'typeDefinitions', 'images', 'assemblies', 'fieldRefs', 'referencedAssemblies', 'attributeData',
                'attributeDataRange', 'unresolvedIndirectCallParameterTypes', 'unresolvedIndirectCallParameterRanges',
                'windowsRuntimeTypeNames', 'windowsRuntimeStrings', 'exportedTypeDefinitions']

    def __init__(self, path):
        m = self.m = open(path, 'rb').read()
        sanity, version = struct.unpack_from('<Ii', m, 0)
        assert sanity == 0xFAB11BAF and version == 39, (hex(sanity), version)
        self.sec = {n: struct.unpack_from('<III', m, 8 + 12 * i) for i, n in enumerate(self.SECTIONS)}
        self.stride = {n: (s[1] // s[2] if s[2] else 0) for n, s in self.sec.items()}
        assert self.stride['typeDefinitions'] == 82, self.stride['typeDefinitions']
        assert self.stride['fields'] == 12 and self.stride['images'] == 36, self.stride

    def u16(self, at):
        return struct.unpack_from('<H', self.m, at)[0]

    def u32(self, at):
        return struct.unpack_from('<I', self.m, at)[0]

    def string(self, i):
        at = self.sec['string'][0] + i
        return self.m[at:self.m.index(0, at)].decode('utf-8', 'replace')

    def rec(self, name, i):
        return self.sec[name][0] + self.stride[name] * i

    def count(self, name):
        return self.sec[name][2]


def method_layout(stride):
    """Il2CppMethodDefinition v39 by its stride: (nameIndex, declaringType, returnType, returnParameterToken,
    parameterStart, genericContainerIndex, token, flags, iflags, slot, parameterCount); the declaring type and the
    generic container are 2 or 4 bytes like the type definition's indices."""
    layouts = {
        32: '<IHIIIHIHHHH',
        34: '<IIIIIHIHHHH',
        36: '<IIIIIIIHHHH',
    }
    return struct.Struct(layouts[stride])


def main():
    so_path, meta_path, out = sys.argv[1:4]
    wanted = set(sys.argv[4:])
    os.makedirs(out, exist_ok=True)
    elf = Elf(so_path)
    meta = Meta(meta_path)
    mfmt = method_layout(meta.stride['methods'])
    ntypes = meta.count('typeDefinitions')

    # Il2CppMetadataRegistration.fieldOffsets: {ntypes, ptr, ntypes, ptr} in .data.rel.ro / .data
    field_offsets = None
    for name in ('.data.rel.ro', '.data'):
        addr, off, size = elf.sections[name]
        d = elf.data
        for at in range(off, off + size - 32, 8):
            if struct.unpack_from('<Q', d, at)[0] == ntypes and struct.unpack_from('<Q', d, at + 16)[0] == ntypes:
                va = addr + at - off
                p1, p2 = elf.ptr(va + 8), elf.ptr(va + 24)
                if p1 and p2:
                    field_offsets = p1
                    print('metadata registration fieldOffsets at', hex(va), '->', hex(p1))
                    break
        if field_offsets:
            break

    def offsets_of(type_index):
        if not field_offsets:
            return None
        p = elf.ptr(field_offsets + 8 * type_index)
        return p or None

    mt = open(os.path.join(out, 'methods.tsv'), 'w', encoding='utf-8')
    ft = open(os.path.join(out, 'fields.tsv'), 'w', encoding='utf-8')
    tt = open(os.path.join(out, 'types.tsv'), 'w', encoding='utf-8')
    type_name = {}
    for i in range(ntypes):
        r = meta.rec('typeDefinitions', i)
        type_name[i] = (meta.string(meta.u32(r + 4)), meta.string(meta.u32(r)))
    # nested types: full names through the declaring type (TypeIndex -> Il2CppType; unknown here), so a nested type
    # keeps its own short name; the image's type range still says where it lives
    total_named = 0
    for im in range(meta.count('images')):
        r = meta.rec('images', im)
        image = meta.string(meta.u32(r))
        if wanted and image not in wanted:
            continue
        first, count = meta.u16(r + 8), meta.u32(r + 10)
        sva = elf.find_string(image)
        module = None
        if sva is not None:
            for place, addend in elf.rel.items():
                if addend == sva:
                    cnt = elf.u32(place + 8)
                    mp = elf.ptr(place + 16)
                    if cnt is not None and mp:
                        module = (place, cnt, mp)
                        break
        print(image, 'types', first, count, 'module', module and (hex(module[0]), module[1], hex(module[2])))
        for ti in range(first, first + count):
            tr = meta.rec('typeDefinitions', ti)
            ns, tn = type_name[ti]
            tt.write('%s\t%s\t%s\n' % (image, ns, tn))
            fstart, mstart = meta.u32(tr + 26), meta.u32(tr + 30)
            mcount, fcount = meta.u16(tr + 58), meta.u16(tr + 62)
            offs = offsets_of(ti)
            for j in range(fcount):
                fr = meta.rec('fields', fstart + j)
                fname, ftype = meta.u32(fr), meta.u32(fr + 4)
                fo = elf.i32(offs + 4 * j) if offs else None
                ft.write('%s\t%s\t%s\t%s\t%d\t%s\n' % (image, ns, tn, meta.string(fname), ftype,
                                                      '-' if fo is None else hex(fo)))
            for j in range(mcount):
                mr = meta.rec('methods', mstart + j)
                v = mfmt.unpack_from(meta.m, mr)
                mname, pstart, token, pcount = v[0], v[4], v[6], v[10]
                params = []
                for k in range(pcount):
                    pr = meta.rec('parameters', pstart + k)
                    params.append(meta.string(meta.u32(pr)))
                va = None
                if module:
                    rid = token & 0xffffff
                    if 0 < rid <= module[1]:
                        va = elf.ptr(module[2] + 8 * (rid - 1)) or None
                if va:
                    total_named += 1
                mt.write('%s\t%s\t%s\t%s\t%s\t%s\n' % (image, ns, tn, meta.string(mname), ','.join(params),
                                                      '-' if not va else hex(va)))
    print('methods with code', total_named)


if __name__ == '__main__':
    main()
