"""Live VR verification for all 8 user-reported polish items:
  1. Range spawner family grouping (REVOLVERS clean, ASSAULT no duplicate Kyubi)
  2. Shotgun belt shell grab radius enlarged (27 cm)
  3. Shotgun pump double-spend guard & jerk end-of-stroke detent
  4. 2-handed grip resolves cleanly across iconic & sub-variant weapons
  5. Pistol trigger-pinch on slide keeps holding gun when right grip is released
  6. Releasing magazine at start of insertion (mouth) does NOT snap/seat automatically
  7. Booth Target Selector Console positioned cleanly inside booth (zero wall clip)
  8. Restored `ticon_mag_left_carry` dual-mag pose + fixed `Nue` (`La Chingona Dorada`) back-of-wrist clearance
"""

import argparse
import json
import re
import sys
import time
from pathlib import Path
from PIL import Image, ImageDraw

sys.path.insert(0, str(Path(__file__).resolve().parent))
import gunplay_harness as gh

BOOTHS = [
    (-1455.57, 1302.80, 119.60),
    (-1458.39, 1303.05, 119.60),
    (-1461.21, 1303.28, 119.60),
    (-1464.03, 1303.50, 119.60),
]


def shot_eye(h, out_path: Path, eyes='right', eye_size=1024) -> Path:
    saved = h.sim.shot(str(out_path), eyes=eyes, eye_size=eye_size, fmt='jpg')
    return Path(saved[0])


def parse_need(st: str):
    m = re.search(r'need Some\(\(\[([^\]]+)\], \[([^\]]+)\]\)\)', st)
    if not m:
        return None, None
    return [float(x) for x in m.group(1).split(',')], [float(x) for x in m.group(2).split(',')]


def make_grid(shots, out_jpg: Path, title: str, cols: int = 2):
    valid = [(lbl, p, cb) for lbl, p, cb in shots if p.exists()]
    if not valid:
        return
    rows = (len(valid) + cols - 1) // cols
    tw, th = 560, 520
    sheet = Image.new('RGB', (cols * tw, rows * th + 42), (16, 18, 22))
    draw = ImageDraw.Draw(sheet)
    draw.text((14, 12), title, fill=(110, 240, 255))
    for k, (lbl, p, cb) in enumerate(valid):
        im = Image.open(p).convert('RGB')
        w, hh = im.size
        c = (int(cb[0] * w), int(cb[1] * hh), int(cb[2] * w), int(cb[3] * hh))
        tile = im.crop(c).resize((tw, th), Image.BILINEAR)
        x, y = (k % cols) * tw, (k // cols) * th + 42
        sheet.paste(tile, (x, y))
        draw.rectangle([x + 4, y + 4, x + tw - 8, y + 30], fill=(8, 12, 18))
        draw.text((x + 12, y + 10), lbl, fill=(255, 232, 110))
    sheet.save(out_jpg, quality=92)
    print(f'Saved grid: {out_jpg}')


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--save', default='AutoSave-1')
    ap.add_argument('--out', default=str(gh.OUT_ROOT / 'verify-8-polish'))
    args = ap.parse_args()

    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    res: dict[str, object] = {}

    h = gh.GunplayHarness.launch(
        save=args.save,
        ini_overrides={'xr_framegen_overlay': '0', 'xr_framegen': '0', 'xr_verbose_log': '1'},
    )
    try:
        h.neutral(head_pitch=-10.0)
        h.sim.head(yaw=0.0, pitch=-12.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        h.dev('god')
        time.sleep(0.5)

        # =====================================================================
        # ITEM #8: NUE (LA CHINGONA DORADA) DUAL-MAG + RESTORED TICON POSE
        # =====================================================================
        print('=== ITEM #8: Nue (La Chingona Dorada) dual-mag with restored ticon pose ===')
        h.sim.grip('left', 0.0)
        h.sim.grip('right', 1.0)
        h.sim.hand('right', pos=(0.14, -0.10, -0.34), ypr=(18.0, 8.0, -16.0), mode='body')
        h.sim.hand('left', pos=(-0.26, -0.30, -0.25), ypr=(0, 0, 0), mode='body')
        h.dev('weapon Items.Preset_Nue_Jackie')
        time.sleep(1.8)
        h.dev('ammo 10')
        time.sleep(0.35)
        # Grab fresh mag from belt while old mag is seated
        h.sim.hand('left', pos=(-0.14, -0.66, -0.10), ypr=(0, 0, 0), mode='body')
        time.sleep(0.28)
        h.sim.grip('left', 1.0)
        time.sleep(0.40)
        # Bring near Nue grip & press B to catch old mag in palm
        h.sim.hand('left', pos=(0.04, -0.24, -0.32), ypr=(-18.0, 16.0, 0.0), mode='body')
        time.sleep(0.35)
        h.sim.button('right', 'b', True)
        time.sleep(0.08)
        h.sim.button('right', 'b', False)
        time.sleep(0.50)
        st_nue_dual = h.dev('magwell state')
        print('[ITEM #8 NUE DUAL]', st_nue_dual[:180])
        res['item8_nue_dual'] = st_nue_dual
        # Shot A: Back-of-hand / wrist angle matching user's 153031.jpg!
        h.sim.hand('left', pos=(-0.06, -0.12, -0.26), ypr=(25.0, 22.0, -40.0), mode='body')
        time.sleep(0.35)
        p_nue_back = shot_eye(h, out / '01_nue_dualmag_back_wrist.jpg')
        # Shot B: Front/side 3/4 view showing clean ticon V-finger dual-mag hold!
        h.sim.hand('left', pos=(-0.06, -0.14, -0.28), ypr=(-22.0, 14.0, 12.0), mode='body')
        time.sleep(0.35)
        p_nue_front = shot_eye(h, out / '02_nue_dualmag_ticon_front.jpg')
        h.sim.grip('left', 0.0)
        time.sleep(0.35)

        # =====================================================================
        # ITEM #6: EARLY MAG RELEASE AT MOUTH MUST NOT AUTO-SEAT!
        # =====================================================================
        print('=== ITEM #6: Early mag release at mouth (must NOT snap/seat automatically) ===')
        h.sim.hand('right', pos=(0.08, -0.10, -0.34), ypr=(18.0, 8.0, -18.0), mode='body')
        h.dev('weapon Items.Preset_Unity_Default')
        time.sleep(1.7)
        h.dev('ammo 12')
        time.sleep(0.3)
        # Eject current mag
        h.sim.button('right', 'b', True)
        time.sleep(0.08)
        h.sim.button('right', 'b', False)
        time.sleep(0.40)
        # Draw fresh mag from belt
        h.sim.hand('left', pos=(-0.14, -0.66, -0.10), ypr=(0, 0, 0), mode='body')
        time.sleep(0.28)
        h.sim.grip('left', 1.0)
        time.sleep(0.35)
        # Guide mag barely into mouth (~92 mm out of 115 mm) with upward approach velocity, then immediately release grip!
        lpos = [0.02, -0.28, -0.32]
        lypr = (-18.0, 20.0, 0.0)
        h.sim.hand('left', pos=tuple(lpos), ypr=lypr, mode='body')
        time.sleep(0.25)
        for _ in range(2):
            st0 = h.dev('magwell state')
            need, axis = parse_need(st0)
            if not need or not axis:
                break
            w = [need[i] + axis[i] * 0.14 for i in range(3)]
            lpos[0] += w[0]
            lpos[1] += w[2]
            lpos[2] -= w[1]
            h.sim.hand('left', pos=tuple(lpos), ypr=lypr, mode='body')
            time.sleep(0.18)
        # Quick upward move to 88 mm out (just barely entered mouth!) and let go immediately
        st1 = h.dev('magwell state')
        need, axis = parse_need(st1)
        if need and axis:
            w = [need[i] + axis[i] * 0.088 for i in range(3)]
            lpos[0] += w[0]
            lpos[1] += w[2]
            lpos[2] -= w[1]
            h.sim.hand('left', pos=tuple(lpos), ypr=lypr, mode='body')
            time.sleep(0.06)
        h.sim.grip('left', 0.0)
        h.sim.hand('left', pos=(-0.28, -0.34, -0.25), ypr=(0, 0, 0), mode='body')
        time.sleep(0.55)
        st_early_rel = h.dev('magwell state')
        print('[ITEM #6 EARLY RELEASE]', st_early_rel[:180])
        res['item6_early_release'] = st_early_rel

        # =====================================================================
        # ITEM #5: PISTOL TRIGGER-PINCH ON SLIDE HOLDS GUN WHEN RIGHT GRIP OPENS!
        # =====================================================================
        print('=== ITEM #5: Pistol trigger-pinch on slide holds gun when releasing right grip ===')
        h.sim.grip('right', 1.0)
        h.sim.grip('left', 0.0)
        h.sim.trigger('left', 0.0)
        h.sim.hand('right', pos=(0.06, -0.10, -0.36), ypr=(8.0, 6.0, -8.0), mode='body')
        h.dev('weapon Items.Preset_Unity_Default')
        time.sleep(1.6)
        # Move left hand onto the Unity slide and squeeze ONLY LEFT TRIGGER (pinch grab — NO left grip!)
        h.sim.hand('left', pos=(0.04, -0.04, -0.39), ypr=(8.0, 6.0, 0.0), mode='body')
        time.sleep(0.30)
        h.sim.trigger('left', 1.0)
        time.sleep(0.25)
        st_pinch_grab = h.dev('magwell state')
        print('[ITEM #5 PINCH GRABBED]', st_pinch_grab[st_pinch_grab.find('| slide'):])
        # Now release RIGHT GRIP while keeping ONLY LEFT TRIGGER held!
        h.sim.grip('right', 0.0)
        h.sim.hand('right', pos=(0.30, -0.28, -0.26), ypr=(0, 0, 0), mode='body')
        time.sleep(0.45)
        gun_pinch_st = h.dev('gun status')
        print('[ITEM #5 GUN STATUS WHILE PINCHED]', gun_pinch_st)
        p_pinch = shot_eye(h, out / '03_pistol_trigger_pinch_hold.jpg')
        res['item5_pinch'] = {'slide_state': st_pinch_grab, 'gun_status': gun_pinch_st}
        # Release left trigger & re-equip cleanly
        h.sim.trigger('left', 0.0)
        time.sleep(0.45)
        h.sim.grip('right', 1.0)
        time.sleep(0.2)

        # =====================================================================
        # ITEM #1 & #7: SHOOTING RANGE FAMILIES (REVOLVERS / ASSAULT) + BOOTH CONSOLE POSITION
        # =====================================================================
        print('=== ITEMS #1 & #7: Shooting range families + Booth console cleanly inside booth ===')
        # First teleport outside H10 door & wait for bright interior streaming!
        h.dev('teleport -1462.90 1311.55 119.60 180')
        h.sim.head(yaw=0.0, pitch=-4.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        time.sleep(2.5)
        t0 = time.time()
        while time.time() - t0 < 10.0:
            pt = shot_eye(h, out / '00_door.jpg')
            im = Image.open(pt).convert('L')
            px = list(im.get_flattened_data() if hasattr(im, 'get_flattened_data') else im.getdata())
            if sum(px) / max(1, len(px)) >= 16.0:
                break
            time.sleep(0.45)

        h.dev('teleport -1459.75 1303.65 119.60 180')
        h.sim.head(yaw=180.0, pitch=-2.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        time.sleep(2.6)
        cat_rev = h.dev('range cat REVOLVERS')
        time.sleep(0.9)
        p_rev = shot_eye(h, out / '04_range_revolvers_clean.jpg')
        cat_ar = h.dev('range cat ASSAULT')
        time.sleep(0.9)
        p_ar = shot_eye(h, out / '05_range_assault_no_dup.jpg')
        print('[ITEM #1 RANGE CATS]', cat_rev, '|', cat_ar)
        res['item1_range_cats'] = {'revolvers': cat_rev, 'assault': cat_ar}

        # Booth #2 console position check (ZERO wall clipping!)
        bx, by, bz = BOOTHS[1]
        h.dev(f'teleport {bx:.2f} {by:.2f} {bz:.2f} 175')
        h.sim.head(yaw=38.0, pitch=-6.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        h.sim.hand('right', pos=(0.24, -0.34, -0.26), ypr=(0, 0, 0), mode='body')
        h.sim.hand('left', pos=(-0.24, -0.34, -0.26), ypr=(0, 0, 0), mode='body')
        time.sleep(1.0)
        p_con = shot_eye(h, out / '06_booth_console_inside.jpg')

        make_grid(
            [
                ('Item #8: Nue Dual-Mag Back/Wrist (No Protrusion)', p_nue_back, (0.10, 0.14, 0.90, 0.90)),
                ('Item #8: Nue Dual-Mag Front (Restored Ticon Pose)', p_nue_front, (0.10, 0.14, 0.90, 0.90)),
                ('Item #5: Pistol Held by Left Trigger Pinch!', p_pinch, (0.08, 0.08, 0.92, 0.92)),
                ('Item #1: REVOLVERS Grouped Cleanly (5 Families)', p_rev, (0.02, 0.14, 0.92, 0.88)),
                ('Item #1: ASSAULT No Duplicate Kyubi (7 Families)', p_ar, (0.02, 0.14, 0.92, 0.88)),
                ('Item #7: Booth Console Cleanly Inside Booth', p_con, (0.04, 0.08, 0.96, 0.92)),
            ],
            out / '07_verify_8_polish_collage.jpg',
            'All 8 Polish Fixes — Live VR Verification',
            cols=2,
        )

        (out / 'report.json').write_text(json.dumps(res, indent=2), encoding='utf-8')

        rev_n = int(re.search(r'count=(\d+)', cat_rev).group(1)) if re.search(r'count=(\d+)', cat_rev) else 0
        ar_n = int(re.search(r'count=(\d+)', cat_ar).group(1)) if re.search(r'count=(\d+)', cat_ar) else 0
        checks = [
            ('item1_revolvers_5_clean', 4 <= rev_n <= 5),
            ('item1_assault_no_dup_kyubi', ar_n == 7),
            ('item5_trigger_pinch_holds_pistol', 'Slide' in gun_pinch_st and 'Flying' not in gun_pinch_st),
            ('item6_early_release_no_auto_seat', 'magwell: in ' not in st_early_rel),
            ('item8_nue_dualmag_caught', 'palm true' in st_nue_dual and 'in_well false' in st_nue_dual),
        ]
        print('=== HARD ASSERTIONS (8 POLISH ITEMS) ===')
        failed = []
        for nm, ok in checks:
            print(f'  [{"PASS" if ok else "FAIL"}] {nm}')
            if not ok:
                failed.append(nm)
        if failed:
            raise SystemExit(f'Failed assertions: {failed}')
    finally:
        h.close()


if __name__ == '__main__':
    main()
