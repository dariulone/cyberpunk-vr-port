"""IDA script (idat -A -a -S"ida_name_methods_elf.py" -o<out.i64> libil2cpp.so): names every IL2CPP method of
methods.tsv (il2cpp_names_v39_elf.py) at its VA and makes functions of the images listed in IL2CPP_FUNC_IMAGES
(comma-separated, default Footlong.dll) -- only of the types in IL2CPP_FUNC_TYPES when given (making all 18 000
functions of Footlong.dll took over half an hour) --, saves the database and quits. No auto-analysis of the whole binary.

IL2CPP_NAMES: the methods.tsv path; IL2CPP_OUT: the database to write; IL2CPP_NAME_IMAGES: only these images named."""
import os
import ida_auto
import ida_funcs
import ida_loader
import ida_name
import ida_pro
import idaapi

NAMES = os.environ['IL2CPP_NAMES']
OUT = os.environ['IL2CPP_OUT']
FUNC_IMAGES = set(os.environ.get('IL2CPP_FUNC_IMAGES', 'Footlong.dll').split(','))
# only these types' methods become functions (comma-separated; empty: every type of the images above)
FUNC_TYPES = set(t for t in os.environ.get('IL2CPP_FUNC_TYPES', '').split(',') if t)
# only these images' methods are named (comma-separated; empty: every image -- 170 000 names take long)
NAME_IMAGES = set(t for t in os.environ.get('IL2CPP_NAME_IMAGES', '').split(',') if t)

base = idaapi.get_imagebase()
seen = {}
made = 0
for line in open(NAMES, encoding='utf-8'):
    image, ns, typ, method, params, va = line.rstrip('\n').split('\t')
    if va == '-' or (NAME_IMAGES and image not in NAME_IMAGES):
        continue
    ea = base + int(va, 16)
    clean = ''.join(c if c.isalnum() or c == '_' else '_' for c in '%s__%s' % (typ, method))
    if ea not in seen:
        seen[ea] = clean
        ida_name.set_name(ea, clean, ida_name.SN_NOWARN | ida_name.SN_NOCHECK | ida_name.SN_FORCE)
    if image in FUNC_IMAGES and (not FUNC_TYPES or typ in FUNC_TYPES) and ida_funcs.add_func(ea):
        made += 1
ida_auto.auto_wait()
print('named', len(seen), 'functions made', made)
ida_loader.save_database(OUT, 0)
ida_pro.qexit(0)
