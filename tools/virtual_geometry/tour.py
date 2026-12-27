"""compare_views in other places of the city: tour.py [compare_views' options] [--places a,b].

Uses the port's development commands (rust/crates/cvr-ffi/src/mechanics/dev_cmd.rs; the marker file cvr_dev_commands
beside the game's executable)."""
import sys
import time

import compare_views
import session

sys.path[:0] = [str(session.ROOT / 'tools/sim_harness')]
import devgame  # noqa: E402

# where saves of the game were made: ground to stand on
PLACES = {
    'lizzies': (-1209.6, 1570.4, 22.9), 'northside': (-1499.3, 2946.2, 7.2), 'kabuki': (-1847.6, 2260.0, 18.2), 'japantown': (-720.1, 751.7, 32.7),
    'littlechina': (-1545.1, 1195.7, 15.9), 'downtown': (-1830.1, -179.3, 7.8), 'glen': (-1449.9, -1033.5, 9.3),
    'vista': (-1231.7, -1006.0, 12.4), 'arroyo': (-268.7, -1581.0, 7.6), 'rancho': (436.1, -2141.7, 14.6), 'pacifica': (-2362.3, -2025.3, 15.1),
    'dogtown': (-2426.1, -2665.1, 28.0), 'badlands': (1622.5, -758.3, 49.9), 'raffen': (3427.8, -356.2, 134.2),
}
YAWS = ((0, -8), (90, -8), (180, -8), (-90, -8))


def land(at, seconds=9):
    """Put there again and again until there is ground to stand on."""
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        devgame.cmd('teleport {} {} {}'.format(at[0], at[1], at[2] + .3), wait='teleport')
        time.sleep(.6)


def main():
    p = compare_views.parser()
    p.add_argument('--places', default=','.join(PLACES))
    p.add_argument('--stream', type=float, default=18, help='seconds a place gets to stream in')
    a = p.parse_args()
    g, s = compare_views.ready(a)
    results = []
    devgame.cmd('god')
    for place in a.places.split(','):
        a.use(1)
        land(PLACES[place])
        time.sleep(a.stream)
        g.set32(session.full('VirtualGeometryMode'), 6)  # the counters stand still in any other
        alive = session.lod(g, 1)['begins']
        a.use(1)
        if not alive:
            print(place, 'INVALID: no main view (dead, or a menu)', flush=True)
            continue
        for yaw, pitch in YAWS[:a.views]:
            results.append(compare_views.view(g, s, a, yaw, pitch, place))
    s.head()
    print('worst', *sorted(results, reverse=True)[:8], sep='\n  ')


if __name__ == '__main__':
    main()
