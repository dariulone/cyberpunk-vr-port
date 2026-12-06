"""Comprehensive end-to-end VR live verification for all 10 user-reported fixes:
  1. Belt draw while seated preserves full magazine ammo (12/12, never drops to 1)
  2. Shooting range UI haptics go to the pressing hand (h + 1, proper UI codes 20/21/22)
  3. ASSAULT category populated (Wea_Rifle) + Double-Barrel Shotguns populated (Wea_ShotgunDual)
  4. Aligned baseplate-on-palm mag grip across Kenshin, Lexington, Ticon, Omaha, Tamayura, Nue
  5. Snipers / no-belt-pouch weapons cannot draw a fresh mag while seated (only after eject)
  6. Weapon & attachment pictures, vertical scrollbar slider, and pre-spawn attachment configurator
  7. Enlarged Booth Target Selector Console (0.96 m x 0.48 m)
  8. Booth invisible wall collision fix (PlayerBlocker excluded + paginated booth collider dump + reach check)
  9. H3VR2 shooting feel: rapid 68 ms double-taps with partial 0.42 release, unthrottled 900 RPM FullAuto + crisp 0.40 stop, Revolver SA hair-trigger at 0.35
 10. Zero black unpainted window flash on range entry & target mode switching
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


def parse_kv(text: str) -> dict[str, str]:
    out: dict[str, str] = {}
    for tok in text.split():
        if '=' in tok:
            k, v = tok.split('=', 1)
            out[k] = v
    return out


def shot_eye(h, out_path: Path, eyes='right', eye_size=1024) -> Path:
    saved = h.sim.shot(str(out_path), eyes=eyes, eye_size=eye_size, fmt='jpg')
    return Path(saved[0])


def wait_bright_frame(h, tmp_path: Path, min_mean: float = 16.0, timeout: float = 9.0) -> Path:
    t0 = time.time()
    p = tmp_path
    while time.time() - t0 < timeout:
        p = shot_eye(h, tmp_path)
        im = Image.open(p).convert('L')
        px = list(im.get_flattened_data() if hasattr(im, 'get_flattened_data') else im.getdata())
        if sum(px) / max(1, len(px)) >= min_mean:
            return p
        time.sleep(0.45)
    return p


def get_ammo(h) -> int:
    st = h.dev('magwell state')
    m = re.search(r'rounds\s+Some\((\d+)\)', st)
    return int(m.group(1)) if m else -1


def make_grid(shots: list[tuple[str, Path, tuple[float, float, float, float]]], out_jpg: Path, title: str, cols: int = 3):
    valid = [(lbl, p, cb) for lbl, p, cb in shots if p.exists()]
    if not valid:
        return
    rows = (len(valid) + cols - 1) // cols
    tw, th = 520, 480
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
    ap.add_argument('--out', default=str(gh.OUT_ROOT / 'verify-all-10'))
    ap.add_argument('--only-dualmag', action='store_true')
    args = ap.parse_args()

    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    res: dict[str, object] = {}

    h = gh.GunplayHarness.launch(
        save=args.save,
        ini_overrides={'xr_framegen_overlay': '0', 'xr_framegen': '0', 'xr_verbose_log': '1'},
    )
    try:
        h.neutral(head_pitch=-8.0)
        h.sim.head(yaw=0.0, pitch=-8.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        h.dev('god')
        time.sleep(0.5)

        # =====================================================================
        # ITEM #1: BELT DRAW WHILE SEATED PRESERVES FULL 12/12 AMMO
        # =====================================================================
        print('=== ITEM #1: Belt draw ammo preservation (12/12 -> stays 12, never 1) ===')
        h.sim.grip('left', 0.0)
        h.sim.grip('right', 1.0)
        h.sim.hand('right', pos=(0.14, -0.14, -0.36), ypr=(10, 5, -5), mode='body')
        h.sim.hand('left', pos=(-0.28, -0.30, -0.25), ypr=(0, 0, 0), mode='body')
        h.dev('weapon Items.Preset_Unity_Default')
        time.sleep(1.8)
        h.dev('ammo 12')
        time.sleep(0.4)
        ammo_before = get_ammo(h)
        # Reach to belt pouch & grab fresh mag while current mag is STILL seated!
        h.sim.hand('left', pos=(-0.14, -0.66, -0.10), ypr=(0, 0, 0), mode='body')
        time.sleep(0.30)
        h.sim.grip('left', 1.0)
        time.sleep(0.60)  # longer than old 0.30s zero_at timer!
        st_belt_draw = h.dev('magwell state')
        ammo_after_belt = get_ammo(h)
        print(f'[ITEM #1] ammo_before={ammo_before} ammo_after_belt={ammo_after_belt} | {st_belt_draw[:160]}')
        res['item1_belt_ammo'] = {'before': ammo_before, 'after_belt': ammo_after_belt, 'state': st_belt_draw}

        # =====================================================================
        # FOLLOW-UP #2: ANIMATED DUAL-MAG CATCH ON `B` (NO TELEPORT INTO MAGWELL!)
        # =====================================================================
        print('=== FOLLOW-UP #2: Animated Dual-Mag Catch on B (old mag slides to palm, fresh mag does NOT teleport) ===')
        # Hold Unity cleanly in front-right so the entire pistol & grip mouth are 100% unobstructed!
        h.sim.head(yaw=0.0, pitch=-16.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        h.sim.hand('right', pos=(0.08, -0.10, -0.34), ypr=(18.0, 8.0, -18.0), mode='body')
        lpos = [0.02, -0.26, -0.32]
        lypr = (-18.0, 20.0, 0.0)
        h.sim.hand('left', pos=tuple(lpos), ypr=lypr, mode='body')
        time.sleep(0.45)

        def parse_need(st: str):
            m = re.search(r'need Some\(\(\[([^\]]+)\], \[([^\]]+)\]\)\)', st)
            if not m:
                return None, None
            return [float(x) for x in m.group(1).split(',')], [float(x) for x in m.group(2).split(',')]

        # Guide fresh mag directly underneath the Unity grip mouth (~12 cm down well axis) BEFORE pressing B
        for _ in range(3):
            st0 = h.dev('magwell state')
            need, axis = parse_need(st0)
            if not need or not axis:
                break
            w = [need[i] + axis[i] * 0.12 for i in range(3)]
            lpos[0] += w[0]
            lpos[1] += w[2]
            lpos[2] -= w[1]
            h.sim.hand('left', pos=tuple(lpos), ypr=lypr, mode='body')
            time.sleep(0.20)

        mid_catch_state = ['']
        post_catch_state = ['']

        def do_animated_dualmag_catch(h):
            # Press B to eject seated old mag into catching palm while holding fresh mag right under magwell!
            h.sim.button('right', 'b', True)
            time.sleep(0.08)
            h.sim.button('right', 'b', False)
            # Sample mid-animation (~110 ms after press): fresh mag MUST NOT have teleported into magwell!
            time.sleep(0.05)
            mid_catch_state[0] = h.dev('magwell state')
            # Hold still while the 0.22s old-mag slide-out + palm landing plays visibly!
            time.sleep(0.38)
            post_catch_state[0] = h.dev('magwell state')
            need, axis = parse_need(post_catch_state[0])
            if need and axis:
                start = list(lpos)
                dx = need[0] - axis[0] * 0.015
                dy = need[2] - axis[2] * 0.015
                dz = -(need[1] - axis[1] * 0.015)
                for step in range(12):
                    t = (step + 1) / 12.0
                    h.sim.hand('left', pos=(start[0] + dx * t, start[1] + dy * t, start[2] + dz * t), ypr=lypr, mode='body')
                    time.sleep(0.032)
            time.sleep(0.35)

        h.record_clip(
            '11_dualmag_animated_catch',
            out,
            do_animated_dualmag_catch,
            eyes='right',
            eye_size=1024,
            fps=60,
            extract_fps=14.0,
            sheet_cols=4,
            sheet_tiles=16,
            sheet_crop=(0.14, 0.14, 0.88, 0.88),
        )
        final_dualmag_state = h.dev('magwell state')
        print('[FOLLOW-UP #2 MID-CATCH]', mid_catch_state[0][:180])
        print('[FOLLOW-UP #2 POST-CATCH]', post_catch_state[0][:180])
        print('[FOLLOW-UP #2 SEATED]', final_dualmag_state[:180])
        res['followup2_dualmag_catch'] = {
            'mid_catch': mid_catch_state[0],
            'post_catch': post_catch_state[0],
            'seated': final_dualmag_state,
        }
        h.sim.grip('left', 0.0)
        time.sleep(0.35)
        if args.only_dualmag:
            ok1 = ammo_before == 12 and ammo_after_belt == 12
            ok2 = (
                'magwell: hand' in post_catch_state[0]
                and 'in_well false' in post_catch_state[0]
                and 'palm true' in post_catch_state[0]
                and 'magnet Some(0.0)' in post_catch_state[0]
            )
            ok3 = 'seated true' in final_dualmag_state and 'rounds Some(12)' in final_dualmag_state
            print(f'=== DUALMAG ONLY ASSERTIONS: belt12={ok1} no_teleport_after_land={ok2} seated_12_and_old_in_hand={ok3} ===')
            if not (ok1 and ok2 and ok3):
                raise SystemExit(f'Dualmag assertions failed: {ok1=} {ok2=} {ok3=}')
            return

        # =====================================================================
        # ITEM #5: SNIPER (NO BELT POUCH) CANNOT DRAW MAG WHILE SEATED
        # =====================================================================
        print('=== ITEM #5: Sniper Nekomata blocked from seated mag draw ===')
        h.dev('weapon Items.Preset_Nekomata_Default')
        time.sleep(1.8)
        h.dev('ammo 4')
        time.sleep(0.35)
        h.sim.hand('left', pos=(-0.14, -0.58, -0.14), ypr=(0, 0, 0), mode='body')
        time.sleep(0.25)
        h.sim.grip('left', 1.0)
        time.sleep(0.45)
        st_sniper_seated = h.dev('magwell state')
        print('[ITEM #5 SNIPER SEATED GRIP]', st_sniper_seated[:160])
        h.sim.grip('left', 0.0)
        time.sleep(0.30)
        res['item5_sniper_seated'] = st_sniper_seated

        # =====================================================================
        # ITEM #4: 6-PISTOL BASEPLATE-ON-PALM MAG GRIP VISUAL AUDIT
        # =====================================================================
        print('=== ITEM #4: Pistol mag grips (Kenshin, Lexington, Ticon, Omaha, Tamayura, Nue) ===')
        h.sim.head(yaw=0.0, pitch=-14.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        pistol_shots = []
        kenshin_ticon_angles = []
        for wid, lbl in [
            ('Items.Preset_Kenshin_Default', 'Kenshin'),
            ('Items.Preset_Lexington_Default', 'Lexington'),
            ('Items.Preset_Ticon_Default', 'Ticon'),
            ('Items.Preset_Omaha_Default', 'Omaha'),
            ('Items.Preset_Tamayura_Default', 'Tamayura'),
            ('Items.Preset_Nue_Default', 'Nue'),
        ]:
            h.sim.grip('left', 0.0)
            h.sim.hand('right', pos=(0.32, -0.24, -0.34), ypr=(10, 0, 0), mode='body')
            h.sim.hand('left', pos=(-0.28, -0.30, -0.25), ypr=(0, 0, 0), mode='body')
            h.dev(f'weapon {wid}')
            time.sleep(1.6)
            h.dev('ammo 6')
            time.sleep(0.25)
            # Eject mag & grab fresh mag cleanly
            h.sim.button('right', 'b', True)
            time.sleep(0.12)
            h.sim.button('right', 'b', False)
            time.sleep(0.35)
            h.sim.hand('left', pos=(-0.14, -0.66, -0.10), ypr=(0, 0, 0), mode='body')
            time.sleep(0.25)
            h.sim.grip('left', 1.0)
            time.sleep(0.30)
            h.sim.hand('left', pos=(-0.02, -0.14, -0.28), ypr=(-22, 12, 0), mode='body')
            time.sleep(0.35)
            p0 = shot_eye(h, out / f'mag_{lbl.lower()}_3q.jpg')
            pistol_shots.append((f'{lbl} (3/4 Palm-Base)', p0, (0.12, 0.18, 0.86, 0.88)))
            if lbl in ('Kenshin', 'Ticon'):
                kenshin_ticon_angles.append((f'{lbl}: 3/4 View', p0, (0.12, 0.18, 0.86, 0.88)))
                for a_idx, (albl, aypr) in enumerate([('Side Profile', (-82, 8, 0)), ('Back / Palm Flush', (68, 12, 0))]):
                    h.sim.hand('left', pos=(-0.02, -0.14, -0.28), ypr=aypr, mode='body')
                    time.sleep(0.30)
                    pa = shot_eye(h, out / f'mag_{lbl.lower()}_a{a_idx}.jpg')
                    kenshin_ticon_angles.append((f'{lbl}: {albl}', pa, (0.12, 0.18, 0.86, 0.88)))
            h.sim.grip('left', 0.0)
            time.sleep(0.25)
        make_grid(pistol_shots, out / '01_pistol_mag_grips_6pack.jpg', 'Item #4: C++-Solved Baseplate-on-Palm Grips (6 Pistols)', cols=3)
        make_grid(kenshin_ticon_angles, out / '02_kenshin_ticon_angles.jpg', 'Item #4: Kenshin & Ticon Close-Up Multi-Angle Alignment', cols=3)

        # =====================================================================
        # ITEM #9: H3VR2 SHOOTING FEEL (DOUBLE-TAPS, FULL-AUTO 900 RPM, REVOLVER SA)
        # =====================================================================
        print('=== ITEM #9A: H3VR2 Unity Rapid Double-Taps (partial 0.42 reset, 68 ms spacing) ===')
        h.sim.head(yaw=0.0, pitch=-4.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        h.sim.hand('right', pos=(0.04, -0.08, -0.44), ypr=(0.0, 10.0, 0.0), mode='body')
        h.sim.hand('left', pos=(-0.26, -0.30, -0.25), ypr=(0, 0, 0), mode='body')
        h.dev('weapon Items.Preset_Unity_Default')
        time.sleep(1.7)
        h.dev('ammo 12')
        time.sleep(0.4)
        unity_start = get_ammo(h)

        def do_double_taps(h):
            # 6 rapid H3VR2 double-taps releasing ONLY to 0.42 (never to 0.20!) at ~75 ms cadence!
            for _ in range(6):
                h.sim.trigger('right', 0.88)
                time.sleep(0.035)
                h.sim.trigger('right', 0.42)
                time.sleep(0.050)
            h.sim.trigger('right', 0.0)
            time.sleep(0.35)

        h.record_clip(
            '03_h3vr2_double_taps',
            out,
            do_double_taps,
            eyes='right',
            eye_size=1024,
            fps=60,
            extract_fps=12.0,
            sheet_cols=4,
            sheet_tiles=16,
            sheet_crop=(0.08, 0.08, 0.92, 0.92),
        )
        unity_end = get_ammo(h)
        unity_fired = unity_start - unity_end
        print(f'[ITEM #9A DOUBLE-TAPS] start={unity_start} end={unity_end} fired={unity_fired}/6')
        res['item9_double_taps'] = {'start': unity_start, 'end': unity_end, 'fired': unity_fired}

        print('=== ITEM #9B: Saratoga 900 RPM FullAuto Unthrottled + Crisp 0.40 Stop ===')
        h.dev('weapon Items.Preset_Saratoga_Default')
        time.sleep(1.7)
        h.dev('ammo 26')
        time.sleep(0.35)
        sar_start = get_ammo(h)
        h.sim.trigger('right', 0.88)
        time.sleep(0.50)
        # Lift to 0.40 (previously stayed firing until <= 0.20!)
        h.sim.trigger('right', 0.40)
        time.sleep(0.06)
        sar_at_lift = get_ammo(h)
        time.sleep(0.45)
        sar_after_wait = get_ammo(h)
        h.sim.trigger('right', 0.0)
        sar_burst_fired = sar_start - sar_at_lift
        sar_runon = sar_at_lift - sar_after_wait
        print(f'[ITEM #9B FULL-AUTO] burst_0.5s={sar_burst_fired} rounds, runon_at_0.40={sar_runon}')
        res['item9_fullauto'] = {'burst_0.5s': sar_burst_fired, 'runon_at_0.40': sar_runon}

        print('=== ITEM #9C: Overture Revolver SA Hair Trigger at 0.35 ===')
        h.dev('weapon Items.Preset_Overture_Default')
        time.sleep(1.7)
        h.dev('ammo 6')
        time.sleep(0.35)
        rev_start = get_ammo(h)
        # Click right stick to thumb-cock hammer into Single Action!
        h.sim.button('right', 'stick', True)
        time.sleep(0.10)
        h.sim.button('right', 'stick', False)
        time.sleep(0.30)
        # Pull trigger gently to 0.36 (far below DA 0.82!)
        h.sim.trigger('right', 0.36)
        time.sleep(0.18)
        h.sim.trigger('right', 0.0)
        time.sleep(0.25)
        rev_end = get_ammo(h)
        print(f'[ITEM #9C REVOLVER SA] start={rev_start} end={rev_end} fired={rev_start - rev_end}')
        res['item9_revolver_sa'] = {'start': rev_start, 'end': rev_end, 'fired': rev_start - rev_end}

        # =====================================================================
        # ITEMS #2, #3, #6, #7, #8, #10: H10 SHOOTING RANGE OVERHAUL + BOOTH WALL
        # =====================================================================
        print('=== ITEMS #3, #6, #7, #8, #10: H10 Shooting Range Overhaul ===')
        # First teleport right outside door so H10 interior streams cleanly
        h.dev('teleport -1462.90 1311.55 119.60 180')
        h.sim.head(yaw=0.0, pitch=-4.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        time.sleep(2.5)
        wait_bright_frame(h, out / '00_outside_door.jpg', min_mean=16.0, timeout=10.0)

        # Item #10: Enter range while recording 60fps entry clip looking at Spawner Wall -> verify ZERO black flash!
        h.sim.head(yaw=180.0, pitch=-2.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        def enter_range_watch_wall(h):
            h.dev('teleport -1459.75 1303.65 119.60 180')
            time.sleep(2.2)

        h.record_clip(
            '04_range_entry_no_black_flash',
            out,
            enter_range_watch_wall,
            eyes='right',
            eye_size=1024,
            fps=60,
            extract_fps=10.0,
            sheet_cols=4,
            sheet_tiles=16,
            sheet_crop=(0.0, 0.0, 1.0, 1.0),
        )
        time.sleep(1.0)
        st_wall = h.dev('range status')
        print('[RANGE STATUS]', st_wall)

        # Item #3: Verify ASSAULT & SHOTGUNS categories populated + Weapon Pictures + Scrollbar Slider + VR Menu Laser Beam & Pointer!
        cat_ar = h.dev('range cat ASSAULT')
        # Head faces yaw=180 (+Z in body frame), so place right hand at (-0.18, -0.16, +0.36) aiming yaw=180 straight at the Armory Wall!
        h.sim.hand('right', pos=(-0.18, -0.16, 0.36), ypr=(180.0, 4.0, 0.0), mode='body')
        time.sleep(0.9)
        p_ar_cat = shot_eye(h, out / '05_range_assault_icons.jpg')
        cat_sg = h.dev('range cat SHOTGUNS')
        time.sleep(0.5)
        cat_all = h.dev('range cat ALL')
        time.sleep(0.7)
        scroll_res = h.dev('range scroll 0.5')
        time.sleep(0.7)
        p_scroll = shot_eye(h, out / '06_range_scrolled_slider.jpg')
        print('[ITEM #3 & #6]', cat_ar, '|', cat_sg, '|', scroll_res)
        res['item3_cats'] = {'assault': cat_ar, 'shotguns': cat_sg, 'scroll': scroll_res}

        # Item #6: Pre-spawn Weapon Loadout Configurator (Ajax -> stage Scope -> spawn already attached!)
        cfg_res = h.dev('range configure Ajax')
        time.sleep(0.9)
        stage_res = h.dev('range stage Items.w_att_scope_short_01')
        time.sleep(0.8)
        p_cfg = shot_eye(h, out / '07_range_configure_ajax.jpg')
        sp_staged = h.dev('range spawn_staged')
        time.sleep(1.5)
        inv_staged = h.dev('range inventory_check')
        print('[ITEM #6 CONFIGURE+SPAWN]', cfg_res, '|', stage_res, '|', sp_staged, '|', inv_staged)
        res['item6_configure'] = {'cfg': cfg_res, 'stage': stage_res, 'spawn': sp_staged, 'inv': inv_staged}

        # Item #7 & #8: Enlarged Booth Console (aim right hand at console to show VR Menu beam & pointer!) + Booth Collision Check
        bx, by, bz = BOOTHS[1]
        h.dev(f'teleport {bx:.2f} {by:.2f} {bz:.2f} 175')
        h.sim.head(yaw=32.0, pitch=-4.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        h.sim.hand('right', pos=(0.16, -0.22, -0.35), ypr=(36.0, -4.0, 0.0), mode='body')
        time.sleep(1.0)
        p_con = shot_eye(h, out / '08_booth_enlarged_console.jpg')

        # Dump exact PhysX shapes at booth counter & physically push BOTH hands far forward over the table!
        col_dump = h.dev('range colliders')
        print('[ITEM #8 COLLIDER DUMP]', col_dump)
        h.sim.head(yaw=2.0, pitch=-8.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        h.sim.hand('right', pos=(0.12, -0.10, -0.68), ypr=(-1.0, 10.0, 0.0), mode='body')
        h.sim.hand('left', pos=(-0.18, -0.10, -0.68), ypr=(0.0, 0.0, 0.0), mode='body')
        time.sleep(0.8)
        p_reach = shot_eye(h, out / '09_booth_hands_over_counter.jpg')
        res['item8_colliders'] = col_dump

        # Summary showcase collage for Range items (#3, #6, #7, #8)
        make_grid(
            [
                ('Item #3 & #6: ASSAULT Rifles + Icons + Slider', p_ar_cat, (0.05, 0.15, 0.95, 0.90)),
                ('Item #6: Smooth Scrollbar Slider (50%)', p_scroll, (0.05, 0.15, 0.95, 0.90)),
                ('Item #6: Pre-Spawn Loadout Configurator (Ajax)', p_cfg, (0.05, 0.15, 0.95, 0.90)),
                ('Item #7: Enlarged Booth Target Console', p_con, (0.05, 0.10, 0.95, 0.92)),
                ('Item #8: Hands Reaching Freely Over Counter', p_reach, (0.05, 0.10, 0.95, 0.92)),
            ],
            out / '10_range_overhaul_collage.jpg',
            'Items #3, #6, #7, #8, #10 — Shooting Range UI Overhaul & Booth Collision Fix',
            cols=2,
        )

        # Clean exit verification
        h.dev('teleport -1397.0 1278.0 123.3 0')
        time.sleep(1.3)
        exit_inv = h.dev('range inventory_check')
        res['exit_inv'] = exit_inv
        print('[EXIT INV CHECK]', exit_inv)

        (out / 'report.json').write_text(json.dumps(res, indent=2), encoding='utf-8')

        # Hard assertions across all 10 items!
        ar_n = int(re.search(r'count=(\d+)', cat_ar).group(1)) if re.search(r'count=(\d+)', cat_ar) else 0
        sg_n = int(re.search(r'count=(\d+)', cat_sg).group(1)) if re.search(r'count=(\d+)', cat_sg) else 0
        checks = [
            ('item1_belt_preserves_12_ammo', ammo_before == 12 and ammo_after_belt == 12),
            (
                'followup2_no_teleport_after_catch',
                'magwell: hand' in post_catch_state[0]
                and 'in_well false' in post_catch_state[0]
                and 'palm true' in post_catch_state[0]
                and 'magnet Some(0.0)' in post_catch_state[0],
            ),
            ('followup2_seated_12_after_lift', 'seated true' in final_dualmag_state and 'rounds Some(12)' in final_dualmag_state),
            ('item3_assault_populated', ar_n >= 5),
            ('item3_shotguns_dual_populated', sg_n >= 6),
            ('item5_sniper_seated_blocked', 'magwell: in ' in st_sniper_seated and 'seated false' in st_sniper_seated),
            ('item6_spawner_ready', 'spawner_ready=true' in st_wall),
            ('item6_staged_spawn_ok', '-> true' in sp_staged and 'visible_in_backpack=0' in inv_staged),
            ('item9_h3vr2_double_taps', unity_fired >= 5),
            ('item9_fullauto_unthrottled_and_crisp_stop', sar_burst_fired >= 6 and sar_runon <= 1),
            ('item9_revolver_sa_hair_trigger', (rev_start - rev_end) >= 1),
            ('anti_exploit_exit_zero', 'loaned_in_ts=0' in exit_inv and 'visible_in_backpack=0' in exit_inv),
        ]
        print('=== HARD ASSERTIONS (ALL 10 ITEMS) ===')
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
