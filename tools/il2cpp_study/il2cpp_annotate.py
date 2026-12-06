"""il2cpp_annotate.py NAMES_DIR DECOMPILED_DIR: the Hex-Rays output of ida_decompile_raw.py made readable -- every
sub_<address> named from methods.tsv (Type__Method), and a legend of the type's instance fields (offset: name) put at
the head of each file, so `*(a1 + 144)` reads as the field it is."""
import re
import sys
from pathlib import Path

names_dir, out_dir = Path(sys.argv[1]), Path(sys.argv[2])
by_va = {}
for line in (names_dir / 'methods.tsv').read_text(encoding='utf-8').splitlines():
    image, ns, typ, method, params, va = line.split('\t')
    if va != '-':
        by_va.setdefault(int(va, 16), '%s__%s' % (typ, method))
fields = {}
for line in (names_dir / 'fields.tsv').read_text(encoding='utf-8').splitlines():
    image, ns, typ, field, tindex, off = line.split('\t')
    if image.startswith('Footlong') and off != '-':
        fields.setdefault(typ, []).append((int(off, 16), field))
sub = re.compile(r'\bsub_([0-9A-Fa-f]+)\b')
for f in sorted(out_dir.glob('*.c')):
    text = f.read_text(encoding='utf-8')
    text = sub.sub(lambda m: by_va.get(int(m.group(1), 16), m.group(0)), text)
    typ = f.stem.split('__')[0]
    legend = ''
    if typ in fields:
        rows = sorted(set(x for x in fields[typ] if x[0] >= 0x10))
        legend = '// fields of %s: %s\n' % (typ, ', '.join('%d=%s' % (o, n) for o, n in rows))
    if not text.startswith('// fields of'):
        text = legend + text
    f.write_text(text, encoding='utf-8')
print('annotated', len(list(out_dir.glob('*.c'))))
