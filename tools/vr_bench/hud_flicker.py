"""HUD FLICKER: bursts of consecutive composed frames (hud_session.py burst / steps) looked at for a HUD that blinks or
jumps: in each region the per-frame difference to the burst's median picture, against the contrast the HUD has there, and
frames that differ from BOTH their neighbours while those agree (a blink of one frame).

    py -3.13 -B tools/vr_bench/hud_flicker.py build/hud-session/<burst> [--regions x0,y0,x1,y1 ...] [--step 1]
"""
import argparse
from pathlib import Path
import sys

import numpy as np
from PIL import Image

# the user's HUD in the 1679x907 preview, both eyes: health, minimap and quest, quick slots, hints and stance
REGIONS = {
    'health L': (300, 125, 460, 175), 'map L': (655, 150, 760, 235), 'slots L': (305, 560, 390, 612), 'hints L': (690, 545, 752, 612),
    'health R': (920, 125, 1060, 175), 'map R': (1280, 150, 1365, 235), 'slots R': (925, 560, 1010, 612), 'hints R': (1310, 545, 1370, 612),
}


def main():
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument('folder')
    p.add_argument('--regions', nargs='*', default=None)
    args = p.parse_args()
    files = sorted(Path(args.folder).glob('burst_*.png'))
    frames = np.stack([np.asarray(Image.open(f).convert('RGB'), dtype=np.int16) for f in files])
    regions = REGIONS if not args.regions else {r: tuple(int(v) for v in r.split(',')) for r in args.regions}
    bad = 0
    print(f'{args.folder}: {len(files)} frames')
    for name, (x0, y0, x1, y1) in regions.items():
        r = frames[:, y0:y1, x0:x1]
        median = np.median(r, axis=0)
        # what the HUD's edges weigh in this region: the strongest tenth of the median's own gradients
        grad = np.abs(np.diff(median, axis=1)).max(axis=2)
        edges = grad >= np.quantile(grad, 0.92)
        contrast = float(grad[edges].mean())
        d = np.abs(r - median)
        hud = np.zeros(median.shape[:2], bool)
        hud[:, :-1] |= edges
        per = d.max(axis=3)[:, hud].mean(axis=1)
        blink = []
        for i in range(1, len(r) - 1):
            a = np.abs(r[i] - r[i - 1]).max(axis=2)[hud].mean()
            b = np.abs(r[i] - r[i + 1]).max(axis=2)[hud].mean()
            c = np.abs(r[i + 1] - r[i - 1]).max(axis=2)[hud].mean()
            if min(a, b) > 3 * c + 0.25 * contrast:
                blink.append(i)
        worst = int(per.argmax())
        flag = blink or per.max() > 0.6 * contrast
        bad += bool(flag)
        print(f'  {name:9s} contrast {contrast:6.1f}  to the median: mean {per.mean():5.1f} max {per.max():5.1f} (frame {worst})  one-frame blinks {blink}'
              + ('   <--' if flag else ''))
    sys.exit(1 if bad else 0)


if __name__ == '__main__':
    main()
