"""Where the main view's triangles are: the LOD table of the running session, one interval of checked frames."""
import collections
import json
import sys
import time

import session

REASONS = {0: '', 1: 'no gain', 2: 'input', 3: 'count', 4: 'buffer'}
STATES = {0: 'building', 1: 'resident', 2: 'nothing', 3: 'free', 4: 'uploading', 5: 'retiring', 6: 'failed', 7: 'cancelled'}


def capture(g, seconds=1.0):
    path = session.vr_bench.PLUGIN_LOG / 'vg_lod.jsonl'
    g.set32('CyberpunkVR_VirtualGeometryLodCheck', 1)
    g.set32('CyberpunkVR_VirtualGeometryLodDump', 1)
    time.sleep(.5)  # the counters are taken by a dump
    first = g.u64('CyberpunkVR_VirtualGeometryLodStats', 0)
    time.sleep(seconds)
    path.unlink(missing_ok=True)
    g.set32('CyberpunkVR_VirtualGeometryLodDump', 1)
    while not path.exists():
        time.sleep(.05)
    time.sleep(.3)
    frames = max(1, g.u64('CyberpunkVR_VirtualGeometryLodStats', 0) - first - 5)
    g.set32('CyberpunkVR_VirtualGeometryLodCheck', 0)
    return [json.loads(line) for line in path.read_text().splitlines()], frames


def main():
    rows, frames = capture(session.game())
    groups = collections.defaultdict(lambda: [0, 0, 0, 0])
    for r in rows:
        r['instances'] = sum(r['choices']) / frames
        r['source'] = r['instances'] * r['indices'] / 3
        r['drawn'] = sum(n * (0 if i == 15 else r['levels'][i - 1][0] if 0 < i <= len(r['levels']) else r['indices']) for i, n in enumerate(r['choices'])) / 3 / frames
        r['hidden'] = r['choices'][15] / frames
        if r['instances']:
            g = groups[(STATES[r['state']], REASONS[r['reason']], r['factory'])]
            for i, v in enumerate((1, r['instances'], r['source'], r['drawn'])):
                g[i] += v
    print(f'{frames} frames; source {sum(r["source"] for r in rows):.0f} drawn {sum(r["drawn"] for r in rows):.0f} triangles a frame')
    for k, v in sorted(groups.items(), key=lambda kv: -kv[1][2]):
        print(f'{k!s:40} chunks {v[0]:5} instances {v[1]:8.1f} source {v[2]:9.0f} drawn {v[3]:9.0f}')
    limit = int(sys.argv[1]) if len(sys.argv) > 1 else 30
    for r in sorted(rows, key=lambda r: -r['drawn'])[:limit]:
        stages = [i for i in range(64) if r['stages'] >> i & 1]
        print(f"{r['drawn']:8.0f} of {r['source']:8.0f} tris {r['indices'] // 3:6} x{r['instances']:5.1f} hidden {r['hidden']:5.1f} vf {r['factory']:2} flags {r['flags']} "
              f"lod {r['lodMask']} {STATES[r['state']]} {REASONS[r['reason']]} stages {stages} half {[round(h, 2) for h in r['half']]} "
              f"levels {[(n // 3, round(e * 1000, 1)) for n, e in r['levels']]}")


if __name__ == '__main__':
    main()
