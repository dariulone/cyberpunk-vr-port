"""reasons.py -- why a draw stays the engine's, each reason brought about in the running game: reasons.py --out FILE.

session.py launch first. In mode 3 (every opaque
static mesh) the port counts each draw it looked at under one reason of 18 (virtual_geometry/admission.rs). For every
situation: the counts, whether anything of the port's own was still drawn, and whether the reason that has to be there is.
What cannot be brought about in a running game is named, not left out. Exit code 1: a situation without its reason, or with
draws of the port's own that it forbids."""
import argparse
import json
import sys
import time

import run_acceptance as acc
import session
from transitions import devgame

CODES = ('admitted mode_off force_fallback unknown_exe other_node other_shader topology predication index_format instances tiny no_binding '
         'device ray_tracing menu_or_loading not_built_yet no_root_page overflow').split()
OWN = 'recorded executed'.split()


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--out')
    p.add_argument('--seconds', type=float, default=4)
    p.add_argument('--ray-tracing', action='store_true', help='the game was started with its ray tracing on: that situation alone')
    a = p.parse_args()
    g, ok = session.game(), True
    put = lambda n, v: g.set32('CyberpunkVR_VirtualGeometry' + n, v)  # noqa: E731

    def situation(name, why, own):
        """`why`: the reason that has to be counted; `own`: draws of the port's own go on."""
        nonlocal ok
        x = acc.read_vg_report(g)
        time.sleep(a.seconds)
        y = acc.read_vg_report(g)
        by = {n: v - u for n, u, v in zip(CODES, x['rejects'], y['rejects']) if v != u}
        drawn = {n: y[n] - x[n] for n in OWN}
        good = (why is None or by.get(why, 0) > 0) and bool(drawn['recorded']) == own and (own or not by.get('admitted'))
        ok &= good
        said = dict(situation=name, ok=good, must_have=why, frames=y['frames'] - x['frames'], reasons=by, **drawn)
        print(json.dumps(said), flush=True)
        if a.out:
            with open(a.out, 'a', encoding='utf-8') as f:
                f.write(json.dumps(said) + '\n')
    try:
        if a.ray_tracing:
            put('CompatFlags', 65)
            put('Mode', 3)
            time.sleep(10)
            situation('ray tracing on', 'ray_tracing', False)
            return
        put('CompatFlags', 0)
        put('Mode', 3)
        time.sleep(15)
        situation('one object class (mode 3 as it is)', 'other_shader', True)
        put('CompatFlags', 65)
        time.sleep(15)
        situation('every opaque static mesh', 'other_node', True)
        situation('draws too small', 'tiny', True)
        put('CompatFlags', 64)
        time.sleep(3)
        situation('several instances not allowed', 'instances', True)
        put('CompatFlags', 65)
        put('ForceFallback', 1)
        time.sleep(3)
        situation('ForceFallback', 'force_fallback', False)
        put('ForceFallback', 0)
        time.sleep(3)
        situation('and back', None, True)
        put('Mode', 0)
        time.sleep(3)
        situation('mode 0', None, False)
        put('Mode', 3)
        time.sleep(3)
        devgame.cmd('menu')
        time.sleep(3)
        situation('the port\'s menu before the eyes', None, True)
        devgame.cmd('menu')
        time.sleep(3)
    finally:
        acc.reset_vg_controls(g)
        put('CompatFlags', 0)
        print('every situation has its reason' if ok else 'A SITUATION DOES NOT')
        if not ok:
            sys.exit(1)


if __name__ == '__main__':
    main()
