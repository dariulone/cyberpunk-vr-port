"""Comprehensive live VR verification for all 5 /goal items:
  1. Sniper PiP scopes see shooting range bullseye target board & 3D VR menus (ForwardNoTXAA).
  2. Weapon grip alignment telemetry (`bare_rel` across weapon classes + missing iconics/presets + dual-wield parity).
  3. Iron-sight & built-in optic POA == POI accuracy across weapon classes on the H10 bullseye target.
  4. Tsunami Nue single-mag (`vrp_mag_nue.ent` zero double/wrist pass-through) + dual-mag (zero 5 cm float) + Lexington dual-mag.
  5. Right-stick click (`stick`) slide-release thumb animation ONLY on spring-slide pistols (Unity YES; Masamune & Shingen NO).
"""
from __future__ import annotations

import argparse
import ctypes
import json
import math
import re
import struct
import sys
import time
from pathlib import Path
from PIL import Image, ImageDraw

sys.path.insert(0, str(Path(__file__).resolve().parent))
import gunplay_harness as gh
from simxr import quat_ypr  # noqa: E402

BOOTHS = [
    (-1455.57, 1302.80, 119.07),
    (-1458.39, 1303.05, 119.07),
    (-1461.21, 1303.28, 119.07),
    (-1464.03, 1303.50, 119.07),
]
RANGE_FWD = (-0.0801, -0.9968, 0.0)
RANGE_RIGHT = (-0.9968, 0.0801, 0.0)


def read_mem(pid: int, addr: int, size: int) -> bytes:
    k32 = ctypes.windll.kernel32
    h = k32.OpenProcess(0x0010, False, pid)
    if not h:
        raise OSError(f'OpenProcess({pid}) failed')
    try:
        buf = ctypes.create_string_buffer(size)
        got = ctypes.c_size_t(0)
        if not k32.ReadProcessMemory(h, ctypes.c_void_p(addr), buf, size, ctypes.byref(got)):
            raise OSError(f'ReadProcessMemory({addr:#x}, {size}) failed')
        return buf.raw[:got.value]
    finally:
        k32.CloseHandle(h)


class LiveTelemetry:
    """Reads live VR muzzle pose, sight-line offset, and camera pos directly from the live DLL PDB (never stale cache)."""

    def __init__(self, pid: int):
        from live_symbols import resolve
        self.pid = pid
        syms = resolve(pid, gh.PLUGIN_DLL, [
            'g_pSharedHands',
            'CyberpunkVR_SightLineOffset',
            'CyberpunkVR_SightLineTick',
            'g_VRViewWorldPos',
        ])
        self.p_shared = int(syms['g_pSharedHands'], 16)
        self.p_sight_off = int(syms['CyberpunkVR_SightLineOffset'], 16)
        self.p_sight_tick = int(syms['CyberpunkVR_SightLineTick'], 16)
        self.p_view_pos = int(syms['g_VRViewWorldPos'], 16)

    def shared_base(self) -> int:
        return struct.unpack('<Q', read_mem(self.pid, self.p_shared, 8))[0]

    def muzzle_and_sight(self):
        base = self.shared_base()
        if not base:
            return None
        # shared[24..27] = muzzle fwd, shared[200..203] = muzzle pos, shared[95] = half ipd
        fwd = struct.unpack('<3f', read_mem(self.pid, base + 24 * 4, 12))
        pos = struct.unpack('<3f', read_mem(self.pid, base + 200 * 4, 12))
        sight = struct.unpack('<3f', read_mem(self.pid, self.p_sight_off, 12))
        tick = struct.unpack('<Q', read_mem(self.pid, self.p_sight_tick, 8))[0]
        vpos = struct.unpack('<3f', read_mem(self.pid, self.p_view_pos, 12))
        return {
            'muzzle_pos': pos,
            'muzzle_fwd': fwd,
            'sight_off': sight,
            'sight_len_mm': math.sqrt(sum(c * c for c in sight)) * 1000.0,
            'sight_tick': tick,
            'view_pos': vpos,
        }


def shot_stereo(h, out_path: Path, eyes='both', eye_size=0) -> list[Path]:
    saved = h.sim.shot(str(out_path), eyes=eyes, eye_size=eye_size, fmt='jpg')
    return [Path(p) for p in saved]


def shot_right(h, out_path: Path, eye_size=1024) -> Path:
    saved = h.sim.shot(str(out_path), eyes='right', eye_size=eye_size, fmt='jpg')
    return Path(saved[0])


def read_log_tail(offset: int) -> tuple[str, int]:
    data = gh.PORT_LOG.read_bytes()
    if offset > len(data):
        offset = 0
    return data[offset:].decode('utf-8', errors='replace'), len(data)


def img_mean(p: Path) -> float:
    im = Image.open(p).convert('L')
    hist = im.histogram()
    total = sum(hist)
    return sum(i * c for i, c in enumerate(hist)) / max(total, 1)


def make_grid(shots, out_jpg: Path, title: str, cols: int = 2, tile_size=(560, 520)):
    valid = [(lbl, p, cb) for lbl, p, cb in shots if p and Path(p).exists()]
    if not valid:
        return
    rows = (len(valid) + cols - 1) // cols
    tw, th = tile_size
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


def solve_aim_at_target(h, tel: LiveTelemetry, target_w: tuple[float, float, float],
                        hand_pos_init=(0.032, -0.055, -0.34), ypr_init=(0.0, 0.0, 0.0),
                        align_eye_behind=True, is_scope=False, iters=12):
    """Closed-loop solver: adjusts right hand orientation so weapon barrel points straight at `target_w`
    AND adjusts right hand position so the sight line (`muzzle + sight_off`) passes directly through the right eye!"""
    pos = list(hand_pos_init)
    yaw, pitch, roll = ypr_init
    h.sim.hand('right', pos=tuple(pos), ypr=(yaw, pitch, roll), mode='body')
    time.sleep(0.32)

    for it in range(iters):
        t = tel.muzzle_and_sight()
        if not t:
            break
        mp = t['muzzle_pos']
        mf = t['muzzle_fwd']
        so = t['sight_off']
        vp = t['view_pos']

        # Effective ray origin (muzzle + sight_off if active, else muzzle + nominal HOB)
        use_so = so if t['sight_len_mm'] > 1.0 else (0.0, 0.0, 0.125 if is_scope else 0.03)
        orig = (mp[0] + use_so[0], mp[1] + use_so[1], mp[2] + use_so[2])
        to_tgt = (target_w[0] - orig[0], target_w[1] - orig[1], target_w[2] - orig[2])
        dist = math.sqrt(sum(c * c for c in to_tgt))
        if dist < 0.2:
            break
        want = tuple(c / dist for c in to_tgt)

        # World yaw & pitch of current muzzle vs desired direction
        cur_yaw = math.degrees(math.atan2(-mf[0], mf[1]))
        want_yaw = math.degrees(math.atan2(-want[0], want[1]))
        dyaw = ((want_yaw - cur_yaw + 180.0) % 360.0) - 180.0

        cur_pitch = math.degrees(math.asin(max(-1.0, min(1.0, mf[2]))))
        want_pitch = math.degrees(math.asin(max(-1.0, min(1.0, want[2]))))
        dpitch = want_pitch - cur_pitch

        yaw += dyaw * 0.78
        pitch += dpitch * 0.78

        if align_eye_behind:
            # Right eye world pos = view_pos + right_vec * 0.032
            eye_r = (vp[0] + RANGE_RIGHT[0] * 0.032, vp[1] + RANGE_RIGHT[1] * 0.032, vp[2])
            # Sight point should lie on ray eye_r + want * relief
            # For Grad sniper rifle, muzzle is ~0.68m ahead of grip (scope aperture is ~0.22m ahead of grip),
            # so muzzle should sit ~0.88m ahead of the right eye (leaving ~18cm eye relief behind the scope!).
            relief = 0.88 if is_scope else 0.48
            want_sight_pt = (eye_r[0] + want[0] * relief, eye_r[1] + want[1] * relief, eye_r[2] + want[2] * relief)
            err_w = (want_sight_pt[0] - orig[0], want_sight_pt[1] - orig[1], want_sight_pt[2] - orig[2])
            dx_body = err_w[0] * RANGE_RIGHT[0] + err_w[1] * RANGE_RIGHT[1]
            dy_body = err_w[2]
            dz_body = -(err_w[0] * RANGE_FWD[0] + err_w[1] * RANGE_FWD[1])
            pos[0] = max(-0.25, min(0.25, pos[0] + dx_body * 0.65))
            pos[1] = max(-0.32, min(0.15, pos[1] + dy_body * 0.65))
            if not is_scope:
                pos[2] = max(-0.62, min(-0.22, pos[2] + dz_body * 0.35))
            else:
                pos[2] = max(-0.52, min(-0.20, pos[2] + dz_body * 0.45))

        h.sim.hand('right', pos=tuple(pos), ypr=(yaw, pitch, roll), mode='body')
        time.sleep(0.14)
        if abs(dyaw) < 0.06 and abs(dpitch) < 0.06 and it >= 5:
            break

    time.sleep(0.25)
    return tuple(pos), (yaw, pitch, roll), tel.muzzle_and_sight()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--save', default='AutoSave-1')
    ap.add_argument('--out', default=str(gh.OUT_ROOT / 'verify-5-goal'))
    args = ap.parse_args()

    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    results: dict[str, object] = {'dll_sha256': gh.dll_sha256_short()}

    h = gh.GunplayHarness.launch(
        save=args.save,
        ini_overrides={'xr_framegen_overlay': '0', 'xr_framegen': '0', 'xr_verbose_log': '1'},
    )
    try:
        tel = LiveTelemetry(h.pid)
        h.neutral(head_pitch=-10.0)
        h.sim.head(yaw=0.0, pitch=-12.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        h.dev('god')
        time.sleep(0.5)

        # =====================================================================
        # ITEM #4: NUE SINGLE MAG (NO DOUBLE / NO WRIST PASS-THROUGH) + DUAL MAG (NO 5 CM FLOAT)
        # =====================================================================
        print('\n=== ITEM #4: Tsunami Nue single-mag & dual-mag + Lexington dual-mag ===')
        h.sim.grip('left', 0.0)
        h.sim.grip('right', 1.0)
        h.sim.hand('right', pos=(0.14, -0.10, -0.34), ypr=(18.0, 8.0, -16.0), mode='body')
        h.sim.hand('left', pos=(-0.26, -0.30, -0.25), ypr=(0, 0, 0), mode='body')
        h.dev('weapon Items.Preset_Nue_Jackie')
        time.sleep(1.8)
        h.dev('ammo 10')
        time.sleep(0.35)

        # 4A: SINGLE loaded `vrp_mag_nue.ent` (pull seated mag straight out of Nue magwell!)
        # Eject into empty left hand or grab directly at well mouth:
        st_w = h.dev('magwell state')
        print('[4A pre-grab]', st_w[:160])
        h.sim.hand('left', pos=(0.05, -0.22, -0.34), ypr=(-15.0, 16.0, 0.0), mode='body')
        time.sleep(0.25)
        # Move directly onto magwell seated position & squeeze left grip to pull out `vrp_mag_nue.ent`
        m = re.search(r'need Some\(\(\[([^\]]+)\], \[([^\]]+)\]\)\)', st_w)
        h.sim.button('right', 'b', True)
        time.sleep(0.08)
        h.sim.button('right', 'b', False)
        time.sleep(0.10)
        h.sim.grip('left', 1.0)
        time.sleep(0.35)
        st_single = h.dev('magwell state')
        print('[4A single after catch]', st_single[:200])
        if 'magwell: hand' not in st_single:
            h.sim.grip('left', 0.0)
            h.dev('weapon Items.Preset_Nue_Jackie')
            time.sleep(1.5)
            h.dev('ammo 10')
            time.sleep(0.25)
            # Drop right onto left hand palm at well base:
            h.sim.hand('left', pos=(0.12, -0.20, -0.34), ypr=(-15.0, 16.0, 0.0), mode='body')
            time.sleep(0.25)
            h.sim.grip('left', 1.0)
            time.sleep(0.15)
            h.sim.button('right', 'b', True)
            time.sleep(0.08)
            h.sim.button('right', 'b', False)
            time.sleep(0.45)
            st_single = h.dev('magwell state')
            print('[4A retry single]', st_single[:200])
        results['item4_nue_single_state'] = st_single
        # Back-of-wrist angle (exact angle of user's 153031.jpg!)
        h.sim.hand('left', pos=(-0.06, -0.12, -0.26), ypr=(25.0, 22.0, -40.0), mode='body')
        time.sleep(0.35)
        p_4a_back = shot_right(h, out / '01_nue_single_back_wrist.jpg')
        # Front/palm angle
        h.sim.hand('left', pos=(-0.06, -0.14, -0.28), ypr=(-22.0, 14.0, 12.0), mode='body')
        time.sleep(0.35)
        p_4a_front = shot_right(h, out / '02_nue_single_front.jpg')
        h.sim.grip('left', 0.0)
        time.sleep(0.35)

        # 4B: DUAL mag on `Nue` (`La Chingona Dorada`)
        h.dev('weapon Items.Preset_Nue_Jackie')
        time.sleep(1.6)
        h.dev('ammo 10')
        time.sleep(0.30)
        h.sim.hand('left', pos=(-0.14, -0.66, -0.10), ypr=(0, 0, 0), mode='body')
        time.sleep(0.28)
        h.sim.grip('left', 1.0)
        time.sleep(0.40)
        h.sim.hand('left', pos=(0.04, -0.24, -0.32), ypr=(-18.0, 16.0, 0.0), mode='body')
        time.sleep(0.35)
        h.sim.button('right', 'b', True)
        time.sleep(0.08)
        h.sim.button('right', 'b', False)
        time.sleep(0.55)
        st_nue_dual = h.dev('magwell state')
        print('[4B nue dual]', st_nue_dual[:200])
        results['item4_nue_dual_state'] = st_nue_dual
        h.sim.hand('left', pos=(-0.06, -0.12, -0.26), ypr=(25.0, 22.0, -40.0), mode='body')
        time.sleep(0.35)
        p_4b_back = shot_right(h, out / '03_nue_dual_back_wrist.jpg')
        h.sim.hand('left', pos=(-0.06, -0.14, -0.28), ypr=(-22.0, 14.0, 12.0), mode='body')
        time.sleep(0.35)
        p_4b_front = shot_right(h, out / '04_nue_dual_front.jpg')
        h.sim.grip('left', 0.0)
        time.sleep(0.35)

        # 4C: DUAL mag on `Lexington` (comparing against user's 152303.jpg!)
        h.dev('weapon Items.Preset_Lexington_Default')
        time.sleep(1.6)
        h.dev('ammo 20')
        time.sleep(0.30)
        h.sim.hand('left', pos=(-0.14, -0.66, -0.10), ypr=(0, 0, 0), mode='body')
        time.sleep(0.28)
        h.sim.grip('left', 1.0)
        time.sleep(0.40)
        h.sim.hand('left', pos=(0.04, -0.24, -0.32), ypr=(-18.0, 16.0, 0.0), mode='body')
        time.sleep(0.35)
        h.sim.button('right', 'b', True)
        time.sleep(0.08)
        h.sim.button('right', 'b', False)
        time.sleep(0.55)
        st_lex_dual = h.dev('magwell state')
        print('[4C lex dual]', st_lex_dual[:200])
        results['item4_lex_dual_state'] = st_lex_dual
        h.sim.hand('left', pos=(-0.06, -0.14, -0.28), ypr=(-22.0, 14.0, 12.0), mode='body')
        time.sleep(0.35)
        p_4c_front = shot_right(h, out / '05_lex_dual_front.jpg')
        h.sim.grip('left', 0.0)
        h.sim.hand('left', pos=(-0.26, -0.30, -0.25), ypr=(0, 0, 0), mode='body')
        time.sleep(0.30)

        make_grid([
            ('4A: Nue SINGLE back-wrist', p_4a_back, (0.12, 0.16, 0.88, 0.92)),
            ('4A: Nue SINGLE front/palm', p_4a_front, (0.12, 0.16, 0.88, 0.92)),
            ('4B: Nue DUAL back-wrist', p_4b_back, (0.12, 0.16, 0.88, 0.92)),
            ('4B: Nue DUAL front (ticon)', p_4b_front, (0.12, 0.16, 0.88, 0.92)),
            ('4C: Lexington DUAL front', p_4c_front, (0.12, 0.16, 0.88, 0.92)),
        ], out / 'grid_item4_mags.jpg', f'ITEM #4: Nue Single & Dual Mag + Lexington Dual ({results["dll_sha256"]})', cols=3)

        # =====================================================================
        # ITEM #5: RIGHT-STICK CLICK SLIDE RELEASE ANIMATION (PISTOL YES, RIFLE/SMG NO)
        # =====================================================================
        print('\n=== ITEM #5: Right-stick click SlideRelease animation (Unity vs Masamune vs Shingen) ===')
        slide_shots = []
        for label, rec in [
            ('Pistol Unity (ANIM ON)', 'Items.Preset_Unity_Default'),
            ('Rifle Masamune (NO ANIM)', 'Items.Preset_Masamune_Default'),
            ('SMG Shingen (NO ANIM)', 'Items.Preset_Shingen_Default'),
        ]:
            h.sim.hand('right', pos=(0.10, -0.06, -0.30), ypr=(32.0, 6.0, -25.0), mode='body')
            h.dev(f'weapon {rec}')
            time.sleep(1.5)
            h.dev('ammo 1')
            time.sleep(0.30)
            # Fire last round so slide/bolt locks back
            h.sim.trigger('right', 1.0)
            time.sleep(0.14)
            h.sim.trigger('right', 0.0)
            time.sleep(0.45)
            st_pre = h.dev('magwell state')
            # Capture locked state + right after R3 click (75 ms = peak of thumb reach/press if animated!)
            sl_off = gh.PORT_LOG.stat().st_size
            h.sim.button('right', 'stick', True)
            time.sleep(0.075)
            p_r3 = shot_right(h, out / f'06_r3_{rec.split("_")[1].lower()}.jpg')
            time.sleep(0.06)
            h.sim.button('right', 'stick', False)
            time.sleep(0.35)
            st_post = h.dev('magwell state')
            sl_tail, _ = read_log_tail(sl_off)
            sl_line = next((l.strip() for l in sl_tail.splitlines() if '[SlideLock]' in l), '')
            print(f'[ITEM #5 {label}] {sl_line} | pre={st_pre[:70]} | post={st_post[:70]}')
            results[f'item5_{rec}'] = {'log': sl_line, 'pre': st_pre, 'post': st_post}
            slide_shots.append((f'{label} | {sl_line[-18:] if sl_line else ""}', p_r3, (0.20, 0.18, 0.92, 0.90)))

        make_grid(slide_shots, out / 'grid_item5_slide_r3.jpg',
                  f'ITEM #5: Right-Stick Click Slide Release ({results["dll_sha256"]})', cols=3)

        # =====================================================================
        # TELEPORT TO H10 SHOOTING RANGE (OUTSIDE DOOR FIRST -> WAIT BRIGHT -> BOOTH #2!)
        # =====================================================================
        print('\n=== Teleporting to H10 Shooting Range ===')
        h.neutral(head_pitch=0.0)
        h.sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        h.dev('teleport -1462.90 1311.55 119.60 180')
        time.sleep(1.2)
        for attempt in range(15):
            ptmp = shot_right(h, out / '_stream_check.jpg', eye_size=512)
            mval = img_mean(ptmp)
            print(f'  stream check #{attempt}: mean={mval:.1f}')
            if mval >= 16.0:
                break
            time.sleep(0.8)
        # Enter Booth #2 (index 1: -1458.39, 1303.05, 119.07) facing downrange (184.6 deg = RANGE_FWD!)
        b1 = BOOTHS[1]
        h.dev(f'teleport {b1[0]:.2f} {b1[1]:.2f} {b1[2] + 0.53:.2f} 184.6')
        time.sleep(2.2)
        st_rng = h.dev('range status')
        print('[RANGE STATUS]', st_rng)
        results['range_status_init'] = st_rng
        # Set bullseye distance to 8.0 m for crisp sight & scope verification
        for _ in range(3):
            st_rng = h.dev('range status')
            if 'dist=8.0m' in st_rng:
                break
            if 'dist=5.0m' in st_rng:
                h.dev('range dist up')
            else:
                h.dev('range dist down')
            time.sleep(0.5)
        time.sleep(1.2)
        st_rng = h.dev('range status')
        print('[RANGE STATUS 8m]', st_rng)
        # Parse actual dist
        m_dist = re.search(r'dist=([0-9.]+)m', st_rng)
        cur_dist = float(m_dist.group(1)) if m_dist else 8.0
        # Exact bullseye board center from shooting_range_targets.rs:323
        bullseye_c = (
            b1[0] + RANGE_FWD[0] * cur_dist,
            b1[1] + RANGE_FWD[1] * cur_dist,
            b1[2] + 1.56,
        )
        console_c = (
            b1[0] + RANGE_FWD[0] * 0.42 + RANGE_RIGHT[0] * 0.78,
            b1[1] + RANGE_FWD[1] * 0.42 + RANGE_RIGHT[1] * 0.78,
            b1[2] + 1.18,
        )
        print(f'Bullseye center ({cur_dist:.1f}m): {bullseye_c}')

        # =====================================================================
        # ITEM #1: SNIPER PiP SCOPE SEES BULLSEYE TARGET BOARD & 3D MENUS!
        # =====================================================================
        print('\n=== ITEM #1: Sniper PiP scope visibility of Bullseye Target & 3D Range Menus ===')
        h.sim.grip('left', 0.0)
        h.sim.grip('right', 0.0)  # neutral input per AGENTS.md!
        h.sim.hand('left', pos=(-0.28, -0.35, -0.25), ypr=(0, 0, 0), mode='body')
        log_off = gh.PORT_LOG.stat().st_size
        h.dev('range spawn Items.Preset_Grad_Default')
        time.sleep(1.5)
        h.dev('range attach Items.w_att_scope_sniper_01 AttachmentSlots.Scope')
        time.sleep(1.6)
        tail_scope, log_off = read_log_tail(log_off)
        for line in tail_scope.splitlines():
            if 'optics' in line.lower() or 'weapon-wrist' in line.lower():
                print('  LOG:', line)

        # Solve sniper rifle scope alignment onto bullseye center (no trigger pull per AGENTS.md!)
        spos, sypr, stel = solve_aim_at_target(
            h, tel, bullseye_c,
            hand_pos_init=(0.032, -0.18, -0.32), ypr_init=(0.0, 0.0, 0.0),
            align_eye_behind=True, is_scope=True, iters=16,
        )
        print(f'[ITEM #1 SCOPE SOLVED] pos={spos} ypr={sypr} sight_len_mm={stel["sight_len_mm"]:.1f}')
        results['item1_scope_bullseye'] = {'pos': spos, 'ypr': sypr, 'tel': stel}
        p_scope_eyes = shot_stereo(h, out / '09_sniper_scope_bullseye.jpg', eyes='both', eye_size=0)
        p_scope_r = [p for p in p_scope_eyes if str(p).endswith('_R.jpg')][0]

        # Small HMD left/right parallax check per AGENTS.md!
        h.sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(-0.015, 1.65, 0.0))
        time.sleep(0.25)
        p_scope_parL = shot_right(h, out / '10_sniper_scope_parallax_L.jpg', eye_size=1024)
        h.sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(+0.015, 1.65, 0.0))
        time.sleep(0.25)
        p_scope_parR = shot_right(h, out / '11_sniper_scope_parallax_R.jpg', eye_size=1024)
        h.sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        time.sleep(0.25)

        # Stand 2.4 m straight behind the 3D Booth Console facing the SAME 184.6 deg yaw so the 3D menu sits dead-ahead!
        con_stand = (
            console_c[0] - RANGE_FWD[0] * 2.4,
            console_c[1] - RANGE_FWD[1] * 2.4,
            b1[2] + 0.53,
        )
        h.dev(f'teleport {con_stand[0]:.2f} {con_stand[1]:.2f} {con_stand[2]:.2f} 184.6')
        time.sleep(0.8)
        h.sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        time.sleep(0.25)
        cpos, cypr, ctel = solve_aim_at_target(
            h, tel, console_c,
            hand_pos_init=(0.032, -0.18, -0.30), ypr_init=(0.0, 0.0, 0.0),
            align_eye_behind=True, is_scope=True, iters=16,
        )
        print(f'[ITEM #1 SCOPE CONSOLE] pos={cpos} ypr={cypr} sight_len_mm={ctel["sight_len_mm"]:.1f}')
        p_scope_con = shot_right(h, out / '12_sniper_scope_console.jpg', eye_size=1024)
        # Return to Booth #2 for Item #3 shooting!
        h.sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(0.0, 1.65, 0.0))
        h.dev(f'teleport {b1[0]:.2f} {b1[1]:.2f} {b1[2] + 0.53:.2f} 184.6')
        time.sleep(0.8)

        make_grid([
            ('1A: Grad Sniper PiP -> Bullseye (full)', p_scope_r, (0.05, 0.05, 0.95, 0.95)),
            ('1B: Grad Sniper PiP -> Bullseye (zoom)', p_scope_r, (0.25, 0.22, 0.75, 0.72)),
            ('1C: Grad Sniper PiP -> 3D Booth Console (zoom)', p_scope_con, (0.22, 0.22, 0.78, 0.78)),
            ('1D: HMD Parallax Left (-1.5cm)', p_scope_parL, (0.25, 0.22, 0.75, 0.72)),
        ], out / 'grid_item1_sniper_scope.jpg', f'ITEM #1: Sniper PiP Scope Sees Bullseye & 3D Range UI ({results["dll_sha256"]})', cols=2)

        # =====================================================================
        # ITEMS #2 & #3: IRON-SIGHT / BUILT-IN OPTIC POA == POI + GRIP ALIGNMENT AUDIT
        # =====================================================================
        print('\n=== ITEMS #2 & #3: Iron-Sight POA == POI & Weapon Grip Alignment Audit ===')
        test_weapons = [
            ('Unity', 'Items.Preset_Unity_Default', True),
            ('Lexington', 'Items.Preset_Lexington_Default', False),
            ('Nue', 'Items.Preset_Nue_Default', False),
            ('Tamayura', 'Items.Preset_Tamayura_Default', False),
            ('Liberty', 'Items.Preset_Liberty_Default', False),
            ('Omaha', 'Items.Preset_Omaha_Default', True),
            ('Ticon_BuiltIn', 'Items.Preset_Ticon_Default', True),
            ('Overture', 'Items.Preset_Overture_Default', True),
            ('Metel', 'Items.Preset_Metel_Default', True),
            ('Burya_BuiltIn', 'Items.Preset_Burya_Default', False),
            ('Ajax_BuiltIn', 'Items.Preset_Ajax_Default', True),
            ('Masamune', 'Items.Preset_Masamune_Default', True),
            ('Shingen_BuiltIn', 'Items.Preset_Shingen_Default', True),
            ('Copperhead', 'Items.Preset_Copperhead_Default', False),
            ('Erebus_SideSight', 'Items.Preset_Borg4a_HauntedGun', True),
            ('Defender', 'Items.Preset_Defender_Default', True),
            ('Chao', 'Items.Preset_Chao_Default', False),
            ('Yukimura', 'Items.Preset_Yukimura_Default', False),
            ('Kappa', 'Items.Preset_Kappa_Default', False),
            ('Tactician_SG', 'Items.Preset_Tactician_Default', False),
        ]
        poa_rows = []
        sight_shots = []
        for label, rec, take_shot in test_weapons:
            h.dev('range reset')
            time.sleep(0.15)
            log_off = gh.PORT_LOG.stat().st_size
            h.dev(f'range spawn {rec}')
            time.sleep(1.35)
            h.dev('ammo 10')
            time.sleep(0.25)

            # Align weapon sight line dead-center on bullseye target at cur_dist
            wpos, wypr, wtel = solve_aim_at_target(
                h, tel, bullseye_c,
                hand_pos_init=(0.032, -0.06, -0.45), ypr_init=(0.0, 0.0, 0.0),
                align_eye_behind=True, is_scope=False, iters=12,
            )
            # Wait briefly so `[weapon-wrist-align]` logs after 0.55 s settled draw
            time.sleep(0.25)
            # Fire 1 shot cleanly (hold longer for LMG Defender spin-up)!
            hold_s = 0.45 if label == 'Defender' else 0.10
            h.sim.trigger('right', 1.0)
            time.sleep(hold_s)
            h.sim.trigger('right', 0.0)
            time.sleep(0.35)

            tail_w, log_off = read_log_tail(log_off)
            align_line = ''
            wrist_line = ''
            hit_line = ''
            for line in tail_w.splitlines():
                if '[weapon-wrist-align]' in line:
                    align_line = line.strip()
                elif '[weapon-wrist]' in line and 'gun=' in line:
                    wrist_line = line.strip()
                elif '[Range] BULLSEYE HIT' in line:
                    hit_line = line.strip()

            shot_p = None
            if take_shot:
                shot_p = shot_right(h, out / f'20_poa_{label.lower()}.jpg', eye_size=1024)
                sight_shots.append((f'{label} (lift={wtel["sight_len_mm"]:.0f}mm)', shot_p, (0.24, 0.24, 0.76, 0.76)))

            row = {
                'label': label,
                'record': rec,
                'sight_len_mm': round(wtel['sight_len_mm'], 1),
                'wrist': wrist_line,
                'align': align_line,
                'hit': hit_line,
            }
            poa_rows.append(row)
            print(f'  [{label:16s}] lift={row["sight_len_mm"]:5.1f}mm | {hit_line or "NO HIT"} | {align_line}')

        results['items2_3_weapons'] = poa_rows
        make_grid(sight_shots, out / 'grid_item3_iron_sights.jpg',
                  f'ITEM #3: Iron-Sight & Built-In Optic POA == POI ({cur_dist:.0f}m, {results["dll_sha256"]})', cols=3)

        # Save JSON summary
        (out / 'results.json').write_text(json.dumps(results, indent=2), encoding='utf-8')
        print('\n=== ALL 5 VERIFICATION TESTS COMPLETE ===')
        print(f'Results written to: {out / "results.json"}')

    finally:
        # Restore simulator pose/inputs and close game cleanly per AGENTS.md!
        try:
            h.sim.grip('left', 0.0)
            h.sim.grip('right', 0.0)
            h.sim.trigger('left', 0.0)
            h.sim.trigger('right', 0.0)
            h.sim.button('right', 'b', False)
            h.sim.button('right', 'stick', False)
            h.neutral(head_pitch=0.0)
        except Exception:
            pass
        h.close()


if __name__ == '__main__':
    main()
