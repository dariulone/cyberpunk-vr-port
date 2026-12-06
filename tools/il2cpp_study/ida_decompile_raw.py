"""IDA script for a raw slice of an ARM64 IL2CPP binary (il2cpp_slice.py made it: the bytes of a code range, loaded at
their own address): the segment made 64-bit, every method of methods.tsv inside it named and made a function, and the
methods whose type is in IL2CPP_DECOMPILE_TYPES decompiled with Hex-Rays into IL2CPP_DECOMPILE_OUT/<Type>__<Method>.c.
Calls to methods outside the slice show as sub_<address>; il2cpp_slice.py names them afterwards from methods.tsv.

    idat -A -a -c -parm -b<base/16> -S"ida_decompile_raw.py" -o<out.i64> slice.bin
"""
import os
import ida_auto
import ida_bytes
import ida_funcs
import ida_hexrays
import ida_ida
import ida_idp
import ida_name
import ida_pro
import ida_segment
import idaapi

NAMES = os.environ['IL2CPP_NAMES']
OUT = os.environ['IL2CPP_DECOMPILE_OUT']
TYPES = set(t for t in os.environ.get('IL2CPP_DECOMPILE_TYPES', '').split(',') if t)
os.makedirs(OUT, exist_ok=True)

seg = ida_segment.get_first_seg()
ida_segment.set_segm_addressing(seg, 2)  # 64-bit
ida_idp.set_processor_type('arm', ida_idp.SETPROC_LOADER)
start, end = seg.start_ea, seg.end_ea
log = open(os.path.join(OUT, '_log.txt'), 'w', encoding='utf-8')
log.write('segment %x..%x\n' % (start, end))
wanted = []
starts = []
for line in open(NAMES, encoding='utf-8'):
    image, ns, typ, method, params, va = line.rstrip('\n').split('\t')
    if va == '-':
        continue
    ea = int(va, 16)
    if not (start <= ea < end):
        continue
    clean = ''.join(c if c.isalnum() or c == '_' else '_' for c in '%s__%s' % (typ, method))
    ida_name.set_name(ea, clean, ida_name.SN_NOWARN | ida_name.SN_NOCHECK | ida_name.SN_FORCE)
    starts.append(ea)
    if image.startswith('Footlong') and typ in TYPES:
        wanted.append((ea, clean, params))
# each function bounded by the next method's start: il2cpp's throw helpers (null reference, index range) are calls
# that never return, so the loader's pattern finder (patfind) makes functions that flow past them into the next
# method; such a function is deleted, and the methods are made from the last one back -- the flow stops at a function
# already there -- with any end still past the next start cut back to it
starts = sorted(set(starts))
nxt = {a: b for a, b in zip(starts, starts[1:])}
ida_auto.auto_wait()  # the pattern finder's functions first, then they are replaced
for ea, _, _ in wanted:
    f = ida_funcs.get_func(ea)
    if f is not None and (f.start_ea != ea or (ea in nxt and f.end_ea > nxt[ea])):
        ida_funcs.del_func(f.start_ea)
for ea, _, _ in sorted(wanted, reverse=True):
    if ida_funcs.get_func(ea) is None:
        ida_funcs.add_func(ea, nxt.get(ea, idaapi.BADADDR))
    f = ida_funcs.get_func(ea)
    if f is not None and f.start_ea == ea and ea in nxt and f.end_ea > nxt[ea]:
        ida_funcs.set_func_end(ea, nxt[ea])
    f = ida_funcs.get_func(ea)
    log.write('made %x (next %x): %s\n' % (ea, nxt.get(ea, 0), f and '%x..%x' % (f.start_ea, f.end_ea)))
ida_auto.auto_wait()
# a method reached by a tail branch becomes a chunk of its caller: cut such chunks off and make the method its own
# function again (Hex-Rays would decompile the owner instead, several methods as one)
start_set = set(starts)
for _ in range(2):
    for ea, _, _ in wanted:
        f = ida_funcs.get_func(ea)
        if f is not None and f.start_ea != ea:
            ida_funcs.remove_func_tail(f, ea)
            f = ida_funcs.get_func(ea)
            if f is not None and f.start_ea != ea:
                ida_funcs.del_func(f.start_ea)
        if ida_funcs.get_func(ea) is None:
            ida_funcs.add_func(ea, nxt.get(ea, idaapi.BADADDR))
        f = ida_funcs.get_func(ea)
        if f is None:
            continue
        it = ida_funcs.func_tail_iterator_t(f)
        tails = []
        ok_ = it.first()
        while ok_:
            c = it.chunk()
            if c.start_ea != f.start_ea and any(c.start_ea <= m < c.end_ea for m in start_set):
                tails.append(c.start_ea)
            ok_ = it.next()
        for t in tails:
            ida_funcs.remove_func_tail(f, t)
    ida_auto.auto_wait()
ok = ida_hexrays.init_hexrays_plugin()
log.write('hexrays %s, %d functions\n' % (ok, len(wanted)))
for ea, clean, params in wanted:
    path = os.path.join(OUT, clean + '.c')
    try:
        cf = ida_hexrays.decompile(ea)
        text = str(cf) if cf else '// decompilation failed'
    except Exception as e:  # noqa: BLE001
        text = '// decompilation failed: %s' % e
    with open(path, 'w', encoding='utf-8') as f:
        f.write('// %s @ 0x%x (%s)\n' % (clean, ea, params))
        f.write(text)
    log.write('%x %s %d\n' % (ea, clean, len(text)))
log.close()
ida_pro.qexit(0)
