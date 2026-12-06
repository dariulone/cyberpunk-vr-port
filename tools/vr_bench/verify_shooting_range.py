"""Live end-to-end verification harness for the H10 Megabuilding 2nd Amendment Shooting Range.

Covers:
  1. Post-quest door unseal/unlock/auto-open (`#q001_dvc_wilson_range_door`)
  2. Back-wall 3D Weapon & Attachment Spawner Wall (families -> variant cards -> scopes/muzzles/mods)
  3. Non-inventory loaned weapons & attachments (`HideInBackpackUI`, zero accumulation on swap)
  4. Active free booth assignment & 3D Booth Target Console
  5. All 4 working interactive target modes with real live shots:
     - Bullseye Precision (real bullet holes on board + booth monitor, MPI ring, motorized distance rail, reset)
     - Reactive Pop-Up & No-Shoot Steel Drill (`mq011_target.ent`)
     - CP2077 Shoot to Thrill Moving Targets (`mq011_target.ent`)
     - CP2077 AR Holographic Gallery (`sq029_ar_target_01.ent` + `sq029_ar_target_boss.ent`)
  6. Zero NPC/NCPD reaction check inside range
  7. Anti-exploit purge check on both teleport-out AND doorway-exit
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


def wait_bright_frame(h, tmp_path: Path, min_mean: float = 18.0, timeout: float = 9.0) -> Path:
    t0 = time.time()
    p = tmp_path
    while time.time() - t0 < timeout:
        p = shot_eye(h, tmp_path)
        im = Image.open(p).convert('L')
        px = list(im.get_flattened_data() if hasattr(im, 'get_flattened_data') else im.getdata())
        mean = sum(px) / max(1, len(px))
        if mean >= min_mean:
            return p
        time.sleep(0.5)
    return p


def fire_burst(h, count: int, spacing: float = 0.24, yaw_sweep: list[float] | None = None, base_ypr=(-1.0, 12.2, 0.0)):
    by, bp, br = base_ypr
    for i in range(count):
        if yaw_sweep is not None:
            y = by + yaw_sweep[i % len(yaw_sweep)]
            h.sim.hand('right', pos=(0.02, -0.06, -0.44), ypr=(y, bp, br), mode='body')
            time.sleep(0.08)
        h.sim.trigger('right', 1.0)
        time.sleep(0.08)
        h.sim.trigger('right', 0.0)
        time.sleep(max(0.06, spacing - 0.08))


def make_collage(items: list[tuple[str, Path]], out_jpg: Path, title: str, cols: int = 3):
    valid = [(lbl, p) for lbl, p in items if p.exists()]
    if not valid:
        return
    rows = (len(valid) + cols - 1) // cols
    tw, th = 640, 480
    sheet = Image.new('RGB', (cols * tw, rows * th + 42), (16, 18, 22))
    draw = ImageDraw.Draw(sheet)
    draw.text((14, 12), title, fill=(110, 240, 255))
    for k, (lbl, p) in enumerate(valid):
        im = Image.open(p).convert('RGB')
        im.thumbnail((tw, th), Image.BILINEAR)
        x = (k % cols) * tw + (tw - im.width) // 2
        y = (k // cols) * th + 42 + (th - im.height) // 2
        sheet.paste(im, (x, y))
        tx, ty = (k % cols) * tw, (k // cols) * th + 42
        draw.rectangle([tx + 4, ty + 4, tx + tw - 8, ty + 30], fill=(8, 12, 18))
        draw.text((tx + 12, ty + 10), lbl, fill=(255, 232, 110))
    sheet.save(out_jpg, quality=92)
    print(f'Saved collage: {out_jpg}')


def wait_for_spawner(h, timeout: float = 12.0) -> str:
    t0 = time.time()
    last = ''
    while time.time() - t0 < timeout:
        last = h.dev('range status')
        kv = parse_kv(last)
        if kv.get('spawner_ready') == 'true' and int(kv.get('catalog_fams', '0')) >= 10:
            return last
        time.sleep(0.4)
    return last


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--save', default='AutoSave-1')
    ap.add_argument('--out', default=str(gh.OUT_ROOT / 'verify-shooting-range'))
    args = ap.parse_args()

    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)

    results: dict[str, object] = {}
    collage_items: list[tuple[str, Path]] = []

    h = gh.GunplayHarness.launch(
        save=args.save,
        ini_overrides={'xr_framegen_overlay': '0', 'xr_framegen': '0'},
    )
    try:
        h.neutral(head_pitch=0.0)
        h.sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        h.dev('god')
        time.sleep(0.4)

        # -----------------------------------------------------------------
        # 1. DOOR UNSEAL / UNLOCK / AUTO-OPEN OUTSIDE H10 2ND AMENDMENT
        # -----------------------------------------------------------------
        print('=== STEP 1: Door access outside H10 2nd Amendment ===')
        h.dev('teleport -1462.90 1311.55 119.60 180')
        h.sim.head(yaw=0.0, pitch=-4.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        time.sleep(2.5)
        p_door = wait_bright_frame(h, out / '01_door_open.jpg', min_mean=18.0, timeout=10.0)
        probe = h.dev('range_probe')
        print('[PROBE OUTSIDE DOOR]\n', probe)
        results['door_probe'] = probe
        collage_items.append(('1. H10 Range Door (Auto-Unsealed & Open)', p_door))

        # -----------------------------------------------------------------
        # 2. ENTER RANGE & INSPECT BACK-WALL WEAPON & ATTACHMENT SPAWNER
        # -----------------------------------------------------------------
        print('=== STEP 2: Enter range & verify Back-Wall Spawner UI ===')
        # Stand at center of booths looking BACKWARD toward the Spawner Wall (SimXR yaw=180 flips view 180 deg to +Y)!
        h.dev('teleport -1459.75 1303.65 119.60 180')
        h.sim.head(yaw=180.0, pitch=-2.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        st_spawner = wait_for_spawner(h, timeout=14.0)
        print('[STATUS AT BACK WALL]', st_spawner)
        results['status_at_wall'] = st_spawner
        time.sleep(0.9)
        p_wall = shot_eye(h, out / '02_spawner_families.jpg')
        collage_items.append(('2. Weapon Spawner Wall (Families)', p_wall))

        fam_res = h.dev('range family Unity')
        print('[OPEN UNITY FAMILY]', fam_res)
        time.sleep(0.8)
        p_var = shot_eye(h, out / '03_spawner_unity_variants.jpg')
        collage_items.append(('3. Unity Family -> Variant Cards', p_var))

        # Spawn Unity + check non-inventory
        sp1 = h.dev('range spawn Items.Preset_Unity_Default')
        time.sleep(1.5)
        inv1 = h.dev('range inventory_check')
        print('[SPAWN UNITY]', sp1, '|', inv1)
        results['spawn_unity'] = {'spawn': sp1, 'inv': inv1}

        # Open Scopes tab & install scope
        tab_res = h.dev('range tab SCOPES')
        time.sleep(0.8)
        p_att = shot_eye(h, out / '04_spawner_scopes.jpg')
        collage_items.append(('4. Attachments Tab (Scopes/Muzzles/Mods)', p_att))

        att1 = h.dev('range attach Items.w_att_scope_short_01 AttachmentSlots.Scope')
        time.sleep(1.0)
        inv2 = h.dev('range inventory_check')
        print('[INSTALL SCOPE]', att1, '|', inv2)
        results['attach_scope'] = {'attach': att1, 'inv': inv2}

        # Swap to Ajax + scope -> verify zero accumulation (previous Unity purged)
        sp2 = h.dev('range spawn Items.Preset_Ajax_Default')
        time.sleep(1.3)
        att2 = h.dev('range attach Items.w_att_scope_short_01 AttachmentSlots.Scope')
        time.sleep(1.0)
        inv_swap = h.dev('range inventory_check')
        st_swap = h.dev('range status')
        print('[SWAP TO AJAX]', sp2, att2, '|', inv_swap, '|', st_swap)
        results['swap_ajax'] = {'inv': inv_swap, 'status': st_swap}

        # Equip Unity + scope for clean booth shooting!
        h.dev('range spawn Items.Preset_Unity_Default')
        time.sleep(1.3)
        h.dev('range attach Items.w_att_scope_short_01 AttachmentSlots.Scope')
        time.sleep(1.0)

        # -----------------------------------------------------------------
        # 3. MOVE TO ASSIGNED FREE BOOTH, INSPECT CONSOLE & ALL 4 MODES
        # -----------------------------------------------------------------
        print('=== STEP 3: Free booth + H3VR2 Bullseye + Live Shooting ===')
        kv = parse_kv(h.dev('range status'))
        booth_idx = int(kv.get('booth', '0'))
        bx, by, bz = BOOTHS[min(booth_idx, len(BOOTHS) - 1)]
        # Face straight downrange
        h.dev(f'teleport {bx:.2f} {by:.2f} {bz:.2f} 175')
        h.sim.head(yaw=0.0, pitch=-4.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        h.sim.grip('right', 1.0)
        # Level pistol dead-center downrange along RANGE_FWD (verified dir=[-0.068,-0.998,-0.008] at ypr=(-1.0, 12.2, 0))!
        h.sim.hand('right', pos=(0.02, -0.06, -0.44), ypr=(-1.0, 12.2, 0.0), mode='body')
        h.sim.hand('left', pos=(-0.26, -0.30, -0.25), ypr=(0.0, 0.0, 0.0), mode='body')
        time.sleep(1.4)
        h.dev('ammo 12')
        time.sleep(0.25)
        p_booth = shot_eye(h, out / '05_booth_overview.jpg')
        collage_items.append(('5. Booth Overview (Console + Bullseye)', p_booth))

        # Look RIGHT (+34 deg in SimXR) at the booth console close-up!
        h.sim.head(yaw=34.0, pitch=-6.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        time.sleep(0.5)
        p_con0 = shot_eye(h, out / '06_booth_console_before.jpg')
        collage_items.append(('6. Booth Console (H3VR2 Target Monitor)', p_con0))

        # Face downrange & record 60fps clip of shooting H3VR2 Bullseye + motorized distance rail!
        h.sim.head(yaw=4.0, pitch=-2.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        h.sim.hand('right', pos=(0.02, -0.06, -0.44), ypr=(-1.0, 12.2, 0.0), mode='body')
        time.sleep(0.7)

        def shoot_bullseye_clip(h):
            # Aim dead-center at bullseye board at 5m and fire 6 rounds with tight realistic group!
            for dy, dp in [(0.0, 0.0), (-0.8, 0.6), (0.9, -0.5), (-0.5, -0.7), (0.7, 0.8), (-0.2, 0.2)]:
                h.sim.hand('right', pos=(0.02, -0.06, -0.44), ypr=(-1.0 + dy, 12.2 + dp, 0.0), mode='body')
                time.sleep(0.08)
                h.sim.trigger('right', 1.0)
                time.sleep(0.07)
                h.sim.trigger('right', 0.0)
                time.sleep(0.14)
            time.sleep(0.25)
            # Glance RIGHT at console to show live bullet holes + score + deviation + MPI circle!
            h.sim.head(yaw=34.0, pitch=-6.0, roll=0.0, pos=(0.0, 1.65, 0.0))
            time.sleep(0.65)
            # Move motorized target rail downrange: 5m -> 8m -> 12m!
            h.sim.head(yaw=4.0, pitch=-2.0, roll=0.0, pos=(0.0, 1.65, 0.0))
            h.dev('range dist up')
            time.sleep(0.60)
            h.dev('range dist up')
            time.sleep(0.80)
            h.sim.hand('right', pos=(0.02, -0.06, -0.44), ypr=(-1.0, 12.2, 0.0), mode='body')
            h.sim.trigger('right', 1.0)
            time.sleep(0.07)
            h.sim.trigger('right', 0.0)
            time.sleep(0.25)

        h.record_clip(
            'm3_h3vr2_bullseye_live',
            out,
            shoot_bullseye_clip,
            eyes='right',
            eye_size=1024,
            fps=60,
            extract_fps=8.0,
            sheet_cols=4,
            sheet_tiles=16,
            sheet_crop=(0.0, 0.0, 1.0, 1.0),
        )
        st_bull = h.dev('range status')
        print('[BULLSEYE AFTER SHOTS]', st_bull)
        results['bullseye_after_shots'] = st_bull

        # Close-up of booth console AFTER live shots (showing bullet holes, score, mm deviation, MPI circle!)
        h.sim.head(yaw=34.0, pitch=-6.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        time.sleep(0.45)
        p_con1 = shot_eye(h, out / '07_booth_console_after_shots.jpg')
        collage_items.append(('7. H3VR2 Monitor After Shots (Hits + MPI)', p_con1))

        # Test reset button & return distance to 5m
        h.dev('range reset')
        h.dev('range dist down')
        h.dev('range dist down')
        time.sleep(0.5)
        results['bullseye_after_reset'] = h.dev('range status')

        # -----------------------------------------------------------------
        # 4. TEST MODES 2, 3, 4 (STEEL DRILL, MOVING CONTEST, AR GALLERY)
        # -----------------------------------------------------------------
        h.sim.head(yaw=2.0, pitch=-2.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        print('=== STEP 4: Mode 2 — H3VR2 Reactive Pop-Up & No-Shoot Steel Drill ===')
        h.dev('ammo 12')
        h.dev('range mode steel')
        time.sleep(1.5)
        p_steel = shot_eye(h, out / '08_mode_steel_drill.jpg')
        collage_items.append(('8. Mode 2: Reactive Pop-Up Steel Drill', p_steel))
        fire_burst(h, 6, spacing=0.22, yaw_sweep=[-13.0, -7.0, 0.0, 0.0, 7.0, 13.0])
        time.sleep(0.4)
        results['steel_status'] = h.dev('range status')
        print('[STEEL STATUS]', results['steel_status'])

        print('=== STEP 5: Mode 3 — CP2077 Shoot to Thrill Moving Targets ===')
        h.dev('ammo 12')
        h.dev('range mode moving')
        time.sleep(1.5)
        p_mov = shot_eye(h, out / '09_mode_moving_contest.jpg')
        collage_items.append(('9. Mode 3: Shoot to Thrill Moving Targets', p_mov))

        def shoot_moving_and_ar_clip(h):
            fire_burst(h, 5, spacing=0.22, yaw_sweep=[-8.0, -3.0, 0.0, 4.0, 8.0])
            time.sleep(0.30)
            h.dev('ammo 12')
            h.dev('range mode ar')
            time.sleep(1.2)
            fire_burst(h, 6, spacing=0.22, yaw_sweep=[-10.0, -4.0, 0.0, 0.0, 5.0, 10.0])
            time.sleep(0.30)

        h.record_clip(
            'm3_moving_and_ar_gallery',
            out,
            shoot_moving_and_ar_clip,
            eyes='right',
            eye_size=1024,
            fps=60,
            extract_fps=8.0,
            sheet_cols=4,
            sheet_tiles=16,
            sheet_crop=(0.0, 0.0, 1.0, 1.0),
        )
        p_ar = shot_eye(h, out / '10_mode_ar_gallery.jpg')
        collage_items.append(('10. Mode 4: CP2077 sq029 AR VR Gallery', p_ar))
        results['ar_status'] = h.dev('range status')
        results['heat_after_shooting'] = h.dev('range inventory_check')
        results['quest_safety'] = h.dev('range quest_check')
        print('[AR GALLERY STATUS]', results['ar_status'], '|', results['heat_after_shooting'])
        print('[QUEST SAFETY CHECK]', results['quest_safety'])

        # -----------------------------------------------------------------
        # 5. ANTI-EXPLOIT CHECK: TELEPORT OUT + DOORWAY EXIT
        # -----------------------------------------------------------------
        print('=== STEP 6: Anti-Exploit Teleport Out & Doorway Exit ===')
        h.dev('range spawn Items.Preset_Unity_Default')
        time.sleep(1.0)
        h.dev('range attach Items.w_att_scope_short_01 AttachmentSlots.Scope')
        time.sleep(0.8)
        before_tp = h.dev('range inventory_check')
        # Teleport far outside Megabuilding H10!
        h.dev('teleport -1397.0 1278.0 123.3 0')
        time.sleep(1.6)
        after_tp_st = h.dev('range status')
        after_tp_inv = h.dev('range inventory_check')
        print('[ANTI-EXPLOIT TELEPORT] before:', before_tp, '| after:', after_tp_inv, '|', after_tp_st)
        results['anti_exploit_teleport'] = {'before': before_tp, 'after_inv': after_tp_inv, 'after_status': after_tp_st}

        # Re-enter, spawn Lexington, then step outside the doorway (Y = 1311.5)!
        h.dev('teleport -1456.80 1303.50 119.60 180')
        time.sleep(1.0)
        h.dev('range spawn Items.Preset_Lexington_Default')
        time.sleep(1.0)
        before_walk = h.dev('range inventory_check')
        h.dev('teleport -1462.90 1311.50 119.60 0')
        time.sleep(1.5)
        after_walk_inv = h.dev('range inventory_check')
        after_walk_st = h.dev('range status')
        print('[ANTI-EXPLOIT DOOR EXIT] before:', before_walk, '| after:', after_walk_inv, '|', after_walk_st)
        results['anti_exploit_door'] = {'before': before_walk, 'after_inv': after_walk_inv, 'after_status': after_walk_st}

        make_collage(collage_items, out / 'm3_shooting_range_summary.jpg', 'H10 2nd Amendment Shooting Range — Full Live Verification', cols=2)

        report_path = out / 'report.json'
        report_path.write_text(json.dumps(results, indent=2), encoding='utf-8')
        print(f'Wrote report: {report_path}')

        # Hard end-to-end assertions
        kv_bull = parse_kv(str(results.get('bullseye_after_shots', '')))
        kv_tp = parse_kv(after_tp_inv)
        kv_door = parse_kv(after_walk_inv)
        kv_heat = parse_kv(str(results.get('heat_after_shooting', '')))
        kv_quest = parse_kv(str(results.get('quest_safety', '')))
        checks = [
            ('door_open', 'open=Some(true)' in probe and 'sealed=Some(false)' in probe),
            ('catalog_loaded', int(parse_kv(st_spawner).get('catalog_fams', '0')) >= 30),
            ('bullseye_hits', int(kv_bull.get('hits', '0')) >= 1 and int(kv_bull.get('score', '0')) > 0),
            ('non_inventory_hidden', kv_heat.get('visible_in_backpack') == '0'),
            ('zero_ncpd_heat', kv_heat.get('heat') == '0'),
            ('quest_safety', kv_quest.get('mq011_active_owns') == 'true' and kv_quest.get('restored_owns') == 'false'),
            ('anti_exploit_teleport', kv_tp.get('loaned_in_ts') == '0' and kv_tp.get('visible_in_backpack') == '0'),
            ('anti_exploit_door_exit', kv_door.get('loaned_in_ts') == '0' and kv_door.get('visible_in_backpack') == '0'),
        ]
        print('=== HARD ASSERTIONS ===')
        failed = []
        for name, ok in checks:
            print(f'  [{"PASS" if ok else "FAIL"}] {name}')
            if not ok:
                failed.append(name)
        if failed:
            raise SystemExit(f'Failed assertions: {failed}')
    finally:
        h.close()


if __name__ == '__main__':
    main()
