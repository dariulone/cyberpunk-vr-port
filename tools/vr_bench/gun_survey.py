"""One gun through the loose-gun chain: drawn, tossed up and caught by the same hand, thrown away and home to its holster.

    py -3.13 -B tools/vr_bench/gun_survey.py <weapon> [video name]

<weapon>: a record given and drawn (no holster place: it is put away where it lands), `holster:<part of a name>` drawn from
the holster the save gives it, or `equip:<record>` put into a free weapon slot (so the holsters make a place) and drawn
from there.

Prints one line per stage and the [GunFlight] log lines of the run; CVR_FFMPEG records the simulator's window.
"""
import os
import re
import subprocess
import sys
import time

import hud_session as hs

left = '--left' in sys.argv
args = [a for a in sys.argv[1:] if a != '--left']
weapon = args[0]
name = args[1] if len(args) > 1 else None
# the drawing hand and the other; a left-hander's poses are the right-hander's mirrored (x)
D, O = ('L', 'R') if left else ('R', 'L')
mx = -1.0 if left else 1.0
s = hs.load()
pid = s['pid']
h = hs.Hands(pid)


def dev(c):
    return hs.hb.dev(c)['answer']


def gun():
    a = dev('gun state')
    return a[5:] if a.startswith('gun: ') else a


def flown(seconds=1.0):
    """Waits for the gun to leave the hand."""
    t0 = time.time()
    while time.time() - t0 < seconds:
        if not gun().startswith('in hand'):
            return True
        time.sleep(0.02)
    return False


def log_mark():
    return hs.hb.PORT_LOG.stat().st_size


def log_since(mark, key='[GunFlight]'):
    with open(hs.hb.PORT_LOG, 'rb') as f:
        f.seek(mark)
        text = f.read().decode('utf-8', 'replace')
    return [ln for ln in text.splitlines() if key in ln]


def wait_log(mark, key, seconds):
    """The log's lines with `key` since `mark`, waited for up to that long (read straight from the file: a dev
    command waits for the port's half-second poll)."""
    t0 = time.time()
    while time.time() - t0 < seconds:
        found = log_since(mark, key)
        if found:
            return found
        time.sleep(0.01)
    return []


def watch(seconds, until=None, every=0.1):
    """The gun's states over that long: (time, phase line); stops early when `until` matches."""
    out, t0 = [], time.time()
    while time.time() - t0 < seconds:
        a = gun()
        out.append((time.time() - t0, a))
        if until and re.search(until, a):
            break
        time.sleep(every)
    return out


def draw_gun():
    if weapon.startswith('holster:'):
        print(dev('holsters draw ' + weapon[8:]))
    elif weapon.startswith('equip:'):
        print(dev('equip ' + weapon[6:]))
        time.sleep(3)
        print(dev('holsters'))
        print(dev('holsters draw ' + weapon[6:]))
    else:
        print(dev('weapon ' + weapon))
    time.sleep(5)


def phase(a):
    m = re.match(r'(\S+) \(0x[0-9a-f]+\) (\w+)', a)
    return f'{m.group(1)} {m.group(2)}' if m else a[:40]


recorder = None
result = {}
try:
    hs.gf.write_ini(hs.gf.ini_with(s['ini'], {'xr_framegen': '0'}))
    mark = log_mark()
    print(dev('hand ' + ('left' if left else 'right')))
    time.sleep(0.5)
    draw_gun()
    h.value(D, 'grip', 1)
    h.glide(D, [0.12 * mx, -0.10, -0.38, 0, 10], 0.3)
    h.glide(O, [-0.20 * mx, -0.30, -0.30, 0, 5], 0.3)
    hs.pose(s, 0, -10)
    time.sleep(1.2)
    a = gun()
    result['drawn'] = ('grips [true, false]' if left else 'grips [false, true]') in a
    print('drawn  :', a[:80])
    if name:
        hwnd = hs.preview_window(pid)
        recorder = subprocess.Popen([os.environ['CVR_FFMPEG'], '-y', '-hide_banner', '-loglevel', 'error', '-f', 'gdigrab', '-framerate', '60', '-i',
                                     f'hwnd={hwnd}', '-t', '40', '-vf', 'crop=trunc(iw/2)*2:trunc(ih/2)*2', '-c:v', 'libx264', '-preset', 'veryfast',
                                     '-crf', '18', '-pix_fmt', 'yuv420p', str(hs.OUT / f'{name}.mp4')], stdin=subprocess.PIPE)
        time.sleep(0.4)
    # up and back into the same hand: the catch window opened on the way down, the grip held
    m0 = log_mark()
    dev('gun toss 0 0 2.3 2 0 0')
    up = bool(wait_log(m0, '] let go:', 1.5))
    h.value(D, 'grip', 0)
    time.sleep(0.30)
    h.value(D, 'grip', 1)
    w = watch(1.5, r'^in hand|Carried|Slide')
    caught = up and any(re.search(r'in the hand$|carried in the other hand', ln) for ln in log_since(m0))
    result['tossed'], result['caught'] = up, caught
    print('toss   :', 'left the hand' if up else 'did NOT leave the hand', '->', ' -> '.join(dict.fromkeys(phase(a) for _, a in w)))
    if not caught:
        w = watch(6.0, r'^in hand')
        h.value(D, 'grip', 0)
        time.sleep(0.3)
        draw_gun()
        h.value(D, 'grip', 1)
        time.sleep(1.0)
    time.sleep(0.6)
    # away: forward and up, spinning; it lands and goes home
    time.sleep(0.5)
    m1 = log_mark()
    dev('gun toss 0.3 3.5 2.0 0 9 3')
    away = bool(wait_log(m1, '] let go:', 1.5))
    result['thrown'] = away
    w = watch(9.0, r'^in hand', 0.25)
    seen = list(dict.fromkeys(phase(a) for _, a in w))
    print('thrown :', ' -> '.join(seen))
    time.sleep(0.6)
    lines = log_since(mark)
    for ln in lines:
        print('  ', ln[:170])
    result['home'] = any('home' in ln and ('holster took it' in ln or 'put away' in ln) for ln in lines)
    print('RESULT', weapon, result)
finally:
    if recorder:
        recorder.communicate(b'q', timeout=20)
    h.close()
    if left:
        dev('hand right')
