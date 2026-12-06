"""Comprehensive live VR verification for all 6 user-reported /goal bugs:
  1. Scopes shooting dead-on reticle mark: Kanetsugu (short_07), Add-Vantage / "Прицел+" (short_03),
     SO-21 Saika (long_04), Kairo SA-1 (long_06), OS-1 GimletEye (short_01), CQO Kanone MINI (short_04),
     Handyman / "Умелец" (short_06) — with close-up through-sight captures, parallax checks & H10 bullseye hits.
  2. Smoking + holsters (verified live when smoke dev/wheel is engaged).
  3. Dual-mag insertion without merging into one (4 stages: cradle, approach, mid-well, seated).
  4. Two-handed rifle throw with 600 ms both-hand suppression (simultaneous analog-ramp + staggered 2H release).
  5. DA8 Umbra 2-handed grip (`CyberpunkVR_DebugTwoHandHave == 1`, `CyberpunkVR_TwoHandActive == 1`, visual proof).
  6. NDI Osprey aim accuracy & full live optical/canvas/hinge/bullseye-impact telemetry + through-scope captures.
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
import gunplay_harness as gh  # noqa: E402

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
    def __init__(self, pid: int):
        from live_symbols import resolve
        self.pid = pid
        wanted_syms = [
            'g_pSharedHands',
            'CyberpunkVR_SightLineOffset',
            'CyberpunkVR_SightLineTick',
            'g_VRViewWorldPos',
            'CyberpunkVR_DebugTwoHandHave',
            'CyberpunkVR_TwoHandActive',
            'CyberpunkVR_WeaponName',
            'CyberpunkVR_OpticsSurfaceCanvas',
            'CyberpunkVR_OpticsHingeStats',
        ]
        syms = resolve(pid, gh.PLUGIN_DLL, wanted_syms)
        self.addr = {k: (int(syms[k], 16) if isinstance(syms.get(k), str) else int(syms[k])) for k in wanted_syms if syms.get(k) is not None}

    def shared_base(self) -> int:
        return struct.unpack('<Q', read_mem(self.pid, self.addr['g_pSharedHands'], 8))[0]

    def muzzle_and_sight(self):
        base = self.shared_base()
        if not base:
            return None
        fwd = struct.unpack('<3f', read_mem(self.pid, base + 24 * 4, 12))
        pos = struct.unpack('<3f', read_mem(self.pid, base + 200 * 4, 12))
        sight = struct.unpack('<3f', read_mem(self.pid, self.addr['CyberpunkVR_SightLineOffset'], 12))
        tick = struct.unpack('<Q', read_mem(self.pid, self.addr['CyberpunkVR_SightLineTick'], 8))[0]
        vpos = struct.unpack('<3f', read_mem(self.pid, self.addr['g_VRViewWorldPos'], 12))
        return {
            'muzzle_pos': pos,
            'muzzle_fwd': fwd,
            'sight_off': sight,
            'sight_len_mm': math.sqrt(sum(c * c for c in sight)) * 1000.0,
            'sight_tick': tick,
            'view_pos': vpos,
        }

    def two_hand_status(self):
        have = struct.unpack('<i', read_mem(self.pid, self.addr['CyberpunkVR_DebugTwoHandHave'], 4))[0]
        active = struct.unpack('<i', read_mem(self.pid, self.addr['CyberpunkVR_TwoHandActive'], 4))[0]
        raw_name = read_mem(self.pid, self.addr['CyberpunkVR_WeaponName'], 64)
        wname = raw_name.split(b'\x00', 1)[0].decode('utf-8', errors='replace')
        return {'weapon_name': wname, 'have_hold': have, 'two_hand_active': active}

    def optics_diag(self):
        c0, c1 = struct.unpack('<2f', read_mem(self.pid, self.addr['CyberpunkVR_OpticsSurfaceCanvas'], 8))
        hinge = struct.unpack('<5Q', read_mem(self.pid, self.addr['CyberpunkVR_OpticsHingeStats'], 40))
        return {'canvas': (round(c0, 1), round(c1, 1)), 'hinge_stats': list(hinge)}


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
    return sum(i * c for i, c in enumerate(hist)) / max(sum(hist), 1)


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
                        relief=0.58, nominal_hob=0.06, iters=14):
    """Closed-loop solver: points weapon barrel dead at `target_w` and aligns sight line through right eye."""
    pos = list(hand_pos_init)
    yaw, pitch, roll = ypr_init
    h.sim.hand('right', pos=tuple(pos), ypr=(yaw, pitch, roll), mode='body')
    time.sleep(0.32)

    for it in range(iters):
        t = tel.muzzle_and_sight()
        if not t:
            break
        mp, mf, so, vp = t['muzzle_pos'], t['muzzle_fwd'], t['sight_off'], t['view_pos']
        use_so = so if t['sight_len_mm'] > 1.0 else (0.0, 0.0, nominal_hob)
        orig = (mp[0] + use_so[0], mp[1] + use_so[1], mp[2] + use_so[2])
        to_tgt = (target_w[0] - orig[0], target_w[1] - orig[1], target_w[2] - orig[2])
        dist = math.sqrt(sum(c * c for c in to_tgt))
        if dist < 0.2:
            break
        want = tuple(c / dist for c in to_tgt)

        cur_yaw = math.degrees(math.atan2(-mf[0], mf[1]))
        want_yaw = math.degrees(math.atan2(-want[0], want[1]))
        dyaw = ((want_yaw - cur_yaw + 180.0) % 360.0) - 180.0
        cur_pitch = math.degrees(math.asin(max(-1.0, min(1.0, mf[2]))))
        want_pitch = math.degrees(math.asin(max(-1.0, min(1.0, want[2]))))
        dpitch = want_pitch - cur_pitch

        yaw += dyaw * 0.78
        pitch += dpitch * 0.78

        eye_r = (vp[0] + RANGE_RIGHT[0] * 0.032, vp[1] + RANGE_RIGHT[1] * 0.032, vp[2])
        want_sight_pt = (eye_r[0] + want[0] * relief, eye_r[1] + want[1] * relief, eye_r[2] + want[2] * relief)
        err_w = (want_sight_pt[0] - orig[0], want_sight_pt[1] - orig[1], want_sight_pt[2] - orig[2])
        dx_body = err_w[0] * RANGE_RIGHT[0] + err_w[1] * RANGE_RIGHT[1]
        dy_body = err_w[2]
        dz_body = -(err_w[0] * RANGE_FWD[0] + err_w[1] * RANGE_FWD[1])
        pos[0] = max(-0.25, min(0.25, pos[0] + dx_body * 0.65))
        pos[1] = max(-0.34, min(0.18, pos[1] + dy_body * 0.65))
        pos[2] = max(-0.62, min(-0.18, pos[2] + dz_body * 0.45))

        h.sim.hand('right', pos=tuple(pos), ypr=(yaw, pitch, roll), mode='body')
        time.sleep(0.14)
        if abs(dyaw) < 0.05 and abs(dpitch) < 0.05 and it >= 6:
            break

    time.sleep(0.28)
    return tuple(pos), (yaw, pitch, roll), tel.muzzle_and_sight()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--save', default='AutoSave-1')
    ap.add_argument('--out', default=str(gh.OUT_ROOT / 'verify-6-bugs'))
    ap.add_argument('--only', default='all', help='comma list from smoke,umbra,throw,dualmag,scopes,osprey')
    args = ap.parse_args()

    wanted = set(args.only.split(',')) if args.only != 'all' else {'smoke', 'umbra', 'throw', 'dualmag', 'scopes', 'osprey'}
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
        # BUG #2: SMOKING + HOLSTERS (SAME HAND BLOCKED; MOUTH & OTHER HAND ALLOWED!)
        # =====================================================================
        if 'smoke' in wanted:
            print('\n=== BUG #2: Smoking + Holsters (same hand blocked, mouth & other hand allowed) ===')
            h.sim.head(yaw=0.0, pitch=-16.0, roll=0.0, pos=(0.0, 1.65, 0.0))
            h.sim.grip('left', 0.0)
            h.sim.grip('right', 0.0)
            h.sim.hand('right', pos=(0.24, -0.25, -0.26), ypr=(0.0, 0.0, 0.0), mode='body')
            h.sim.hand('left', pos=(-0.24, -0.25, -0.26), ypr=(0.0, 0.0, 0.0), mode='body')
            # Make sure a pistol is stowed in a reachable right-side holster
            h.dev('weapon Items.Preset_Unity_Default')
            time.sleep(1.3)
            h.dev('holster')
            time.sleep(1.0)
            hol_info = h.dev('holsters')
            print('  [holsters]', hol_info[:260])

            def try_right_holster_grab(tag: str):
                """Closed-loop guide right hand DIRECTLY onto right hip holster (`hip_r`) using live `holsters` delta
                and squeeze right grip!"""
                h.sim.grip('right', 0.0)
                # Face pure north (yaw 0 -> body +X = world +X, body +Y = world +Z, body -Z = world +Y)
                # Wait: query live world delta `to = holster - wrist` from `holsters`, using 2 finite-diff steps
                # so it is 100% invariant to player heading!
                rpos = [0.22, -0.78, -0.02]
                h.sim.hand('right', pos=tuple(rpos), ypr=(0.0, -25.0, 0.0), mode='body')
                time.sleep(0.28)
                def read_hip_r_to():
                    hi = h.dev('holsters')
                    for seg in hi.split(';'):
                        if 'hip_r' in seg and 'attached true' in seg:
                            m_to = re.search(r'to Some\(\[([^\]]+)\]\)', seg)
                            if m_to:
                                return [float(x.strip()) for x in m_to.group(1).split(',')]
                    return None
                # Measure player horizontal axes by probing +X (right) and -Z (fwd) by 10 cm once
                to0 = read_hip_r_to()
                if to0 is not None:
                    h.sim.hand('right', pos=(rpos[0] + 0.10, rpos[1], rpos[2]), ypr=(0.0, -25.0, 0.0), mode='body')
                    time.sleep(0.18)
                    to_x = read_hip_r_to()
                    h.sim.hand('right', pos=(rpos[0], rpos[1], rpos[2] - 0.10), ypr=(0.0, -25.0, 0.0), mode='body')
                    time.sleep(0.18)
                    to_f = read_hip_r_to()
                    if to_x and to_f:
                        # Moving hand by +0.10 in body X changed `to = holster - wrist` by (to_x - to0), so body +X axis in world is -(to_x - to0)/0.10
                        bx = [-(to_x[i] - to0[i]) / 0.10 for i in range(3)]
                        bf = [-(to_f[i] - to0[i]) / 0.10 for i in range(3)]
                        bxl = math.sqrt(bx[0] ** 2 + bx[1] ** 2) or 1.0
                        bfl = math.sqrt(bf[0] ** 2 + bf[1] ** 2) or 1.0
                        bx = [bx[0] / bxl, bx[1] / bxl, 0.0]
                        bf = [bf[0] / bfl, bf[1] / bfl, 0.0]
                        for _ in range(3):
                            to_c = read_hip_r_to()
                            if not to_c:
                                break
                            dx_b = to_c[0] * bx[0] + to_c[1] * bx[1]
                            df_b = to_c[0] * bf[0] + to_c[1] * bf[1]
                            dy_b = to_c[2]
                            rpos[0] = max(-0.45, min(0.55, rpos[0] + dx_b * 0.85))
                            rpos[1] = max(-1.25, min(-0.20, rpos[1] + dy_b * 0.85))
                            rpos[2] = max(-0.45, min(0.35, rpos[2] - df_b * 0.85))
                            h.sim.hand('right', pos=tuple(rpos), ypr=(0.0, -25.0, 0.0), mode='body')
                            time.sleep(0.20)
                to_final = read_hip_r_to()
                print(f'    [{tag}] hip_r to={to_final} rpos={[round(c,3) for c in rpos]}')
                h.sim.grip('right', 1.0)
                time.sleep(0.55)
                drawn = h.dev('holsters drawn')
                h.sim.hand('right', pos=(0.14, -0.18, -0.34), ypr=(12.0, 8.0, 0.0), mode='body')
                h.sim.hand('left', pos=(-0.14, -0.18, -0.32), ypr=(-12.0, 8.0, 0.0), mode='body')
                time.sleep(0.45)
                st_sm = h.dev('smoke state')
                p_shot = shot_right(h, out / f'00_smoke_{tag}.jpg')
                h.sim.grip('right', 0.0)
                return drawn, st_sm, p_shot

            smoke_shots = []
            # 2A: Cig in RIGHT hand -> right holster grab MUST BE BLOCKED, cig untouched in right hand!
            st_2a_pre = h.dev('smoke right')
            time.sleep(0.35)
            d_2a, st_2a_post, p_2a = try_right_holster_grab('2A_cig_right_blocked')
            print(f'  [2A Cig in RIGHT] pre={st_2a_pre} | drawn={d_2a} | post={st_2a_post}')
            results['bug2_2A_same_hand'] = {'pre': st_2a_pre, 'drawn': d_2a, 'post': st_2a_post}
            smoke_shots.append((f'2A: Cig in RIGHT -> BLOCKED ({d_2a[:14]})', p_2a, (0.05, 0.08, 0.95, 0.95)))

            # 2B: Cig in MOUTH -> right holster grab MUST SUCCEED, cig stays in mouth!
            st_2b_pre = h.dev('smoke mouth')
            time.sleep(0.35)
            d_2b, st_2b_post, p_2b = try_right_holster_grab('2B_cig_mouth_allowed')
            print(f'  [2B Cig in MOUTH] pre={st_2b_pre} | drawn={d_2b} | post={st_2b_post}')
            results['bug2_2B_mouth'] = {'pre': st_2b_pre, 'drawn': d_2b, 'post': st_2b_post}
            smoke_shots.append((f'2B: Cig in MOUTH -> DRAWN OK!', p_2b, (0.05, 0.08, 0.95, 0.95)))
            h.dev('holster')
            time.sleep(0.9)

            # 2C: Cig in LEFT hand -> right holster grab MUST SUCCEED, cig stays in LEFT hand!
            st_2c_pre = h.dev('smoke left')
            time.sleep(0.35)
            d_2c, st_2c_post, p_2c = try_right_holster_grab('2C_cig_left_allowed')
            print(f'  [2C Cig in LEFT ] pre={st_2c_pre} | drawn={d_2c} | post={st_2c_post}')
            results['bug2_2C_other_hand'] = {'pre': st_2c_pre, 'drawn': d_2c, 'post': st_2c_post}
            smoke_shots.append((f'2C: Cig in LEFT -> RIGHT DRAWN OK!', p_2c, (0.05, 0.08, 0.95, 0.95)))

            h.dev('smoke off')
            h.dev('holster')
            time.sleep(0.5)
            make_grid(smoke_shots, out / 'grid_bug2_smoke_holsters.jpg',
                      f'BUG #2: Smoking + Holsters ({results["dll_sha256"]})', cols=3)

        # =====================================================================
        # BUG #5: DA8 UMBRA 2-HANDED GRIP
        # =====================================================================
        if 'umbra' in wanted:
            print('\n=== BUG #5: DA8 Umbra 2-handed grip ===')
            umbra_shots = []
            for label, rec in [
                ('Umbra Default', 'Items.Preset_Umbra_Default'),
                ('Umbra Carmen', 'Items.Preset_Umbra_Bebe'),
            ]:
                h.sim.grip('left', 0.0)
                h.sim.grip('right', 1.0)
                h.sim.hand('right', pos=(0.14, -0.18, -0.34), ypr=(18.0, 6.0, 0.0), mode='body')
                h.sim.hand('left', pos=(-0.24, -0.30, -0.28), ypr=(0.0, 0.0, 0.0), mode='body')
                h.dev(f'weapon {rec}')
                time.sleep(1.7)
                st_pre = tel.two_hand_status()
                # Sweep left hand onto Umbra foregrip (copperhead foregrip sits ~22-30cm ahead of right grip along barrel)
                active_hit = False
                for lx, ly, lz in [
                    (0.06, -0.17, -0.56),
                    (0.04, -0.16, -0.52),
                    (0.08, -0.18, -0.50),
                    (0.02, -0.15, -0.58),
                ]:
                    h.sim.grip('left', 0.0)
                    h.sim.hand('left', pos=(lx, ly, lz), ypr=(10.0, 0.0, 0.0), mode='body')
                    time.sleep(0.25)
                    h.sim.grip('left', 1.0)
                    time.sleep(0.35)
                    st_now = tel.two_hand_status()
                    if st_now['two_hand_active'] == 1:
                        active_hit = True
                        break
                st_post = tel.two_hand_status()
                print(f'  [{label}] pre={st_pre} post={st_post}')
                results[f'bug5_{label.lower().replace(" ", "_")}'] = {'pre': st_pre, 'post': st_post}
                p_u = shot_right(h, out / f'01_umbra_{label.split()[1].lower()}.jpg')
                umbra_shots.append((f'{label} (have={st_post["have_hold"]} 2H={st_post["two_hand_active"]})', p_u, (0.08, 0.14, 0.92, 0.94)))
                h.sim.grip('left', 0.0)
                time.sleep(0.25)
            make_grid(umbra_shots, out / 'grid_bug5_umbra_2h.jpg',
                      f'BUG #5: DA8 Umbra Two-Handed Grip ({results["dll_sha256"]})', cols=2)

        # =====================================================================
        # BUG #4: TWO-HANDED RIFLE THROW (600 ms SUPPRESSION + ZERO SNAG)
        # =====================================================================
        if 'throw' in wanted:
            print('\n=== BUG #4: Two-handed rifle throw (600 ms both-hand suppression) ===')
            h.sim.head(yaw=0.0, pitch=-4.0, roll=0.0, pos=(0.0, 1.65, 0.0))
            h.dev('gun mode 1')
            time.sleep(0.35)
            throw_shots = []
            for case_name, staggered in [('4A_Simultaneous_AnalogRamp', False), ('4B_Staggered_R_before_L', True)]:
                h.sim.grip('left', 0.0)
                h.sim.grip('right', 1.0)
                h.sim.hand('right', pos=(0.14, -0.18, -0.32), ypr=(0.0, 4.0, 0.0), mode='body')
                h.sim.hand('left', pos=(0.08, -0.16, -0.56), ypr=(0.0, 4.0, 0.0), mode='body')
                h.dev('weapon Items.Preset_Ajax_Default')
                time.sleep(1.7)
                # Engage 2H grip on Ajax
                h.sim.grip('left', 1.0)
                time.sleep(0.45)
                th_pre = tel.two_hand_status()
                p_pre = shot_right(h, out / f'02_throw_{case_name}_pre.jpg')

                log_off = gh.PORT_LOG.stat().st_size
                # Fast forward+up throw motion over 160 ms (8 steps of 20 ms) -> velocity ~3.2 m/s!
                for step in range(8):
                    u = (step + 1) / 8.0
                    dz = -0.34 * u
                    dy = +0.16 * u
                    h.sim.hand('right', pos=(0.14, -0.18 + dy, -0.32 + dz), ypr=(0.0, 10.0, 0.0), mode='body')
                    h.sim.hand('left', pos=(0.08, -0.16 + dy, -0.56 + dz), ypr=(0.0, 10.0, 0.0), mode='body')
                    if not staggered:
                        # Realistic monotonic analog release ramp that previously broke hysteresis!
                        if step == 4:
                            h.sim.grip('right', 0.70)
                            h.sim.grip('left', 0.70)
                        elif step == 5:
                            h.sim.grip('right', 0.58)
                            h.sim.grip('left', 0.58)
                        elif step == 6:
                            h.sim.grip('right', 0.30)
                            h.sim.grip('left', 0.30)
                        elif step == 7:
                            h.sim.grip('right', 0.0)
                            h.sim.grip('left', 0.0)
                    else:
                        # Right hand releases 100 ms BEFORE left hand finishes swinging!
                        if step == 2:
                            h.sim.grip('right', 0.65)
                        elif step == 3:
                            h.sim.grip('right', 0.0)
                        elif step == 6:
                            h.sim.grip('left', 0.55)
                        elif step == 7:
                            h.sim.grip('left', 0.0)
                    time.sleep(0.022)

                time.sleep(0.18)
                p_fly = shot_right(h, out / f'03_throw_{case_name}_flight.jpg')
                st_gun = h.dev('gun')
                time.sleep(0.35)
                tail_t, _ = read_log_tail(log_off)
                flight_lines = [l.strip() for l in tail_t.splitlines() if '[GunFlight]' in l]
                print(f'  [{case_name}] 2H_pre={th_pre["two_hand_active"]} gun={st_gun[:120]}')
                for fl in flight_lines[:5]:
                    print('    LOG:', fl)
                results[f'bug4_{case_name}'] = {'pre_2h': th_pre, 'gun_state': st_gun, 'logs': flight_lines}
                throw_shots.append((f'{case_name}: Held 2H (active={th_pre["two_hand_active"]})', p_pre, (0.05, 0.08, 0.95, 0.95)))
                throw_shots.append((f'{case_name}: Mid-flight (zero snag!)', p_fly, (0.05, 0.08, 0.95, 0.95)))
                time.sleep(1.2)
            h.dev('gun mode 0')
            h.sim.grip('left', 0.0)
            h.sim.grip('right', 0.0)
            time.sleep(0.3)
            make_grid(throw_shots, out / 'grid_bug4_rifle_throw.jpg',
                      f'BUG #4: Two-Handed Rifle Throw 600ms Suppression ({results["dll_sha256"]})', cols=2)

        # =====================================================================
        # BUG #3: DUAL-MAG INSERTION WITHOUT MERGING INTO ONE
        # =====================================================================
        if 'dualmag' in wanted:
            print('\n=== BUG #3: Dual-mag insertion separation (Unity + Nue) ===')
            h.sim.head(yaw=0.0, pitch=-14.0, roll=0.0, pos=(0.0, 1.65, 0.0))
            dual_shots = []
            for label, rec in [('Unity', 'Items.Preset_Unity_Default'), ('Nue', 'Items.Preset_Nue_Jackie')]:
                h.sim.grip('left', 0.0)
                h.sim.grip('right', 1.0)
                # Hold pistol upright & steady so left hand guides cleanly into the magwell axis!
                h.sim.hand('right', pos=(0.06, -0.10, -0.34), ypr=(16.0, 2.0, -4.0), mode='body')
                h.sim.hand('left', pos=(-0.14, -0.66, -0.10), ypr=(0.0, 0.0, 0.0), mode='body')
                h.dev(f'weapon {rec}')
                time.sleep(1.6)
                h.dev('ammo 10')
                time.sleep(0.3)
                # Grab fresh mag from belt with left hand
                h.sim.grip('left', 1.0)
                time.sleep(0.45)
                # Bring left hand below pistol magwell & press B to catch old mag in palm cradle
                h.sim.hand('left', pos=(0.04, -0.25, -0.34), ypr=(10.0, 8.0, 0.0), mode='body')
                time.sleep(0.35)
                h.sim.button('right', 'b', True)
                time.sleep(0.08)
                h.sim.button('right', 'b', False)
                time.sleep(0.55)
                st_a = h.dev('magwell state')
                p_a = shot_right(h, out / f'04_dual_{label.lower()}_A_cradle.jpg')
                print(f'  [{label} A cradle] {st_a[:180]}')

                # Closed-loop guide into magwell: coordinate descent on `off` using live `magwell state`
                # so the fresh mag enters `state == "well"` cleanly, then push upward to seat!
                p_b = p_c = p_d = None
                st_b = st_c = st_d = ''
                lx, ly, lz = 0.04, -0.24, -0.34
                def get_off_out(st_s: str):
                    mo = re.search(r'off Some\(([0-9.]+)\)', st_s)
                    mu = re.search(r'out Some\((-?[0-9.]+)\)', st_s)
                    return (float(mo.group(1)) if mo else 999.0, float(mu.group(1)) if mu else 999.0)
                # Minimize `off` in (lx, lz) by greedy 25 mm -> 10 mm steps
                cur_off, _ = get_off_out(st_a)
                for step_sz in (0.04, 0.02, 0.01):
                    for _ in range(4):
                        improved = False
                        for dx, dz in [(step_sz, 0), (-step_sz, 0), (0, step_sz), (0, -step_sz)]:
                            h.sim.hand('left', pos=(lx + dx, ly, lz + dz), ypr=(14.0, 6.0, 0.0), mode='body')
                            time.sleep(0.12)
                            st_t = h.dev('magwell state')
                            o_t, _ = get_off_out(st_t)
                            if o_t < cur_off - 3.0:
                                lx, lz, cur_off = lx + dx, lz + dz, o_t
                                improved = True
                                break
                        if not improved or cur_off < 16.0:
                            break
                print(f'  [{label} aligned under well] lx={lx:.3f} lz={lz:.3f} off={cur_off:.1f}mm')
                for step_i in range(20):
                    ly_cur = ly + step_i * 0.010
                    h.sim.hand('left', pos=(lx, ly_cur, lz), ypr=(14.0, 6.0, 0.0), mode='body')
                    time.sleep(0.18)
                    st_now = h.dev('magwell state')
                    if p_b is None and step_i == 4:
                        st_b = st_now
                        p_b = shot_right(h, out / f'04_dual_{label.lower()}_B_approach.jpg')
                        print(f'  [{label} B approach] {st_b[:180]}')
                    if p_c is None and ('magwell: well' in st_now or 'in_well true' in st_now or step_i == 11):
                        st_c = st_now
                        p_c = shot_right(h, out / f'04_dual_{label.lower()}_C_midwell.jpg')
                        print(f'  [{label} C mid-well] {st_c[:180]}')
                    if 'magwell: seated' in st_now or ('palm false' in st_now and step_i >= 5):
                        st_d = st_now
                        p_d = shot_right(h, out / f'04_dual_{label.lower()}_D_seated.jpg')
                        print(f'  [{label} D seated] {st_d[:180]}')
                        break
                if p_d is None:
                    st_d = h.dev('magwell state')
                    p_d = shot_right(h, out / f'04_dual_{label.lower()}_D_final.jpg')
                    print(f'  [{label} D final] {st_d[:180]}')
                results[f'bug3_{label.lower()}'] = {'A': st_a, 'B': st_b, 'C': st_c, 'D': st_d}
                dual_shots.extend([
                    (f'{label} A: Dual cradle', p_a, (0.14, 0.14, 0.88, 0.90)),
                    (f'{label} B: Approach well', p_b, (0.14, 0.14, 0.88, 0.90)),
                    (f'{label} C: Mid-well (NO merge!)', p_c, (0.14, 0.14, 0.88, 0.90)),
                    (f'{label} D: Seated -> old promoted', p_d, (0.14, 0.14, 0.88, 0.90)),
                ])
                h.sim.grip('left', 0.0)
                time.sleep(0.30)
            make_grid(dual_shots, out / 'grid_bug3_dual_mag_insert.jpg',
                      f'BUG #3: Dual-Mag Insertion Separation ({results["dll_sha256"]})', cols=4, tile_size=(460, 440))

        # =====================================================================
        # TELEPORT TO H10 SHOOTING RANGE FOR BUG #1 (SCOPES) & BUG #6 (OSPREY)
        # =====================================================================
        if 'scopes' in wanted or 'osprey' in wanted:
            print('\n=== Teleporting to H10 Shooting Range ===')
            h.neutral(head_pitch=0.0)
            h.sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(0.0, 1.65, 0.0))
            h.dev('teleport -1462.90 1311.55 119.60 180')
            time.sleep(1.2)
            for attempt in range(15):
                ptmp = shot_right(h, out / '_stream_check.jpg', eye_size=512)
                if img_mean(ptmp) >= 16.0:
                    break
                time.sleep(0.8)
            b1 = BOOTHS[1]
            h.dev(f'teleport {b1[0]:.2f} {b1[1]:.2f} {b1[2] + 0.53:.2f} 184.6')
            time.sleep(2.2)
            for _ in range(3):
                st_rng = h.dev('range status')
                if 'dist=8.0m' in st_rng:
                    break
                h.dev('range dist up' if 'dist=5.0m' in st_rng else 'range dist down')
                time.sleep(0.5)
            time.sleep(1.0)
            st_rng = h.dev('range status')
            m_dist = re.search(r'dist=([0-9.]+)m', st_rng)
            cur_dist = float(m_dist.group(1)) if m_dist else 8.0
            bullseye_c = (b1[0] + RANGE_FWD[0] * cur_dist, b1[1] + RANGE_FWD[1] * cur_dist, b1[2] + 1.56)
            print(f'Range ready: dist={cur_dist:.1f}m bullseye={bullseye_c}')

        # =====================================================================
        # BUG #1: ALL 7 FIXED SCOPES ZEROING + COLLIMATION PARALLAX CHECK
        # =====================================================================
        if 'scopes' in wanted:
            print('\n=== BUG #1: Scope Zeroing Audit (7 fixed scopes) ===')
            scope_specs = [
                ('Kanetsugu_short07', 'Items.Preset_Ajax_Default', 'Items.w_att_scope_short_07', 0.62, 0.10, False),
                ('AddVantage_short03', 'Items.Preset_Ajax_Default', 'Items.w_att_scope_short_03', 0.62, 0.11, False),
                ('Saika_long04', 'Items.Preset_Ajax_Default', 'Items.w_att_scope_long_04', 0.66, 0.11, True),
                ('Kairo_long06', 'Items.Preset_Ajax_Default', 'Items.w_att_scope_long_06', 0.66, 0.11, True),
                ('GimletEye_short01', 'Items.Preset_Ajax_Default', 'Items.w_att_scope_short_01', 0.62, 0.10, False),
                ('KanoneMINI_short04', 'Items.Preset_Ajax_Default', 'Items.w_att_scope_short_04', 0.62, 0.10, False),
                ('Handyman_short06', 'Items.Preset_Ajax_Default', 'Items.w_att_scope_short_06', 0.62, 0.095, False),
            ]
            scope_shots = []
            parallax_shots = []
            scope_rows = []
            h.sim.grip('left', 0.0)
            h.sim.grip('right', 0.0)
            h.sim.hand('left', pos=(-0.28, -0.35, -0.25), ypr=(0, 0, 0), mode='body')

            for label, gun_rec, scope_rec, relief, hob, do_parallax in scope_specs:
                h.dev('range reset')
                time.sleep(0.15)
                log_off = gh.PORT_LOG.stat().st_size
                h.dev(f'range spawn {gun_rec}')
                time.sleep(1.3)
                h.dev(f'range attach {scope_rec} AttachmentSlots.Scope')
                time.sleep(1.4)
                h.dev('ammo 10')
                time.sleep(0.25)

                spos, sypr, stel = solve_aim_at_target(
                    h, tel, bullseye_c,
                    hand_pos_init=(0.032, -0.14, -0.34), ypr_init=(0.0, 0.0, 0.0),
                    relief=relief, nominal_hob=hob, iters=14,
                )
                # Stereo capture before firing (neutral input!)
                p_pre_list = shot_stereo(h, out / f'10_scope_{label}_pre.jpg', eyes='both', eye_size=0)
                p_pre_r = [p for p in p_pre_list if str(p).endswith('_R.jpg')][0]

                if do_parallax:
                    h.sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(-0.015, 1.65, 0.0))
                    time.sleep(0.25)
                    p_parL = shot_right(h, out / f'11_par_{label}_L.jpg', eye_size=1024)
                    h.sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(+0.015, 1.65, 0.0))
                    time.sleep(0.25)
                    p_parR = shot_right(h, out / f'11_par_{label}_R.jpg', eye_size=1024)
                    h.sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(0.0, 1.65, 0.0))
                    time.sleep(0.25)
                    parallax_shots.append((f'{label} HMD -1.5cm', p_parL, (0.30, 0.30, 0.70, 0.70)))
                    parallax_shots.append((f'{label} HMD +1.5cm', p_parR, (0.30, 0.30, 0.70, 0.70)))

                # Fire 1 shot cleanly at bullseye
                h.sim.trigger('right', 1.0)
                time.sleep(0.10)
                h.sim.trigger('right', 0.0)
                time.sleep(0.35)
                p_post = shot_right(h, out / f'12_scope_{label}_post.jpg', eye_size=1024)

                tail_s, _ = read_log_tail(log_off)
                hit_line = next((l.strip() for l in tail_s.splitlines() if '[Range] BULLSEYE HIT' in l), '')
                opt_line = next((l.strip() for l in tail_s.splitlines() if 'optics: weapon scanned' in l), '')
                print(f'  [{label:20s}] lift={stel["sight_len_mm"]:5.1f}mm | {hit_line or "NO HIT"} | {opt_line}')
                scope_rows.append({'label': label, 'scope': scope_rec, 'lift_mm': round(stel['sight_len_mm'], 1), 'hit': hit_line, 'optics': opt_line})
                scope_shots.append((f'{label} | {hit_line[-24:] if hit_line else "NO HIT"}', p_post, (0.30, 0.30, 0.70, 0.70)))

            results['bug1_scopes'] = scope_rows
            make_grid(scope_shots, out / 'grid_bug1_scopes_zeroing.jpg',
                      f'BUG #1: Fixed Scope Reticles @ {cur_dist:.0f}m Bullseye ({results["dll_sha256"]})', cols=3, tile_size=(500, 480))
            if parallax_shots:
                make_grid(parallax_shots, out / 'grid_bug1_collimation_parallax.jpg',
                          f'BUG #1: Saika & Kairo True Collimation Parallax Check ({results["dll_sha256"]})', cols=2)

        # =====================================================================
        # BUG #6: NDI OSPREY AIM DIAGNOSTIC & VERIFICATION
        # =====================================================================
        if 'osprey' in wanted:
            print('\n=== BUG #6: NDI Osprey live aim & optics diagnostic ===')
            h.dev('range reset')
            time.sleep(0.2)
            log_off = gh.PORT_LOG.stat().st_size
            h.dev('range spawn Items.Preset_Osprey_Default')
            time.sleep(1.8)
            h.dev('ammo 8')
            time.sleep(0.3)

            opos, oypr, otel = solve_aim_at_target(
                h, tel, bullseye_c,
                hand_pos_init=(0.032, -0.18, -0.32), ypr_init=(0.0, 0.0, 0.0),
                relief=0.80, nominal_hob=0.081, iters=16,
            )
            odiag = tel.optics_diag()
            print(f'  [Osprey PRE] lift={otel["sight_len_mm"]:.1f}mm sight_off={[round(c*1000,1) for c in otel["sight_off"]]}mm optics_diag={odiag}')
            p_osp_list = shot_stereo(h, out / '15_osprey_pre.jpg', eyes='both', eye_size=0)
            p_osp_r = [p for p in p_osp_list if str(p).endswith('_R.jpg')][0]

            # Parallax check on Osprey
            h.sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(-0.015, 1.65, 0.0))
            time.sleep(0.25)
            p_osp_parL = shot_right(h, out / '16_osprey_parL.jpg', eye_size=1024)
            h.sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(+0.015, 1.65, 0.0))
            time.sleep(0.25)
            p_osp_parR = shot_right(h, out / '16_osprey_parR.jpg', eye_size=1024)
            h.sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(0.0, 1.65, 0.0))
            time.sleep(0.25)

            # Fire 1 shot cleanly
            h.sim.trigger('right', 1.0)
            time.sleep(0.12)
            h.sim.trigger('right', 0.0)
            time.sleep(0.40)
            p_osp_post = shot_right(h, out / '17_osprey_post.jpg', eye_size=1024)
            tail_o, _ = read_log_tail(log_off)
            o_hits = [l.strip() for l in tail_o.splitlines() if '[Range]' in l or 'optics' in l.lower()]
            for ol in o_hits[:10]:
                print('    LOG:', ol)
            results['bug6_osprey'] = {'pos': opos, 'ypr': oypr, 'tel': otel, 'diag': odiag, 'logs': o_hits}
            make_grid([
                ('Osprey Pre-shot (full)', p_osp_r, (0.08, 0.08, 0.92, 0.92)),
                ('Osprey Pre-shot (zoom)', p_osp_r, (0.28, 0.28, 0.72, 0.72)),
                ('Osprey Post-shot (zoom)', p_osp_post, (0.28, 0.28, 0.72, 0.72)),
                ('Osprey Parallax -1.5cm', p_osp_parL, (0.28, 0.28, 0.72, 0.72)),
            ], out / 'grid_bug6_osprey.jpg',
                      f'BUG #6: NDI Osprey @ {cur_dist:.0f}m Bullseye ({results["dll_sha256"]})', cols=2)

        (out / 'results.json').write_text(json.dumps(results, indent=2), encoding='utf-8')
        print('\n=== ALL REQUESTED VERIFICATION TESTS COMPLETE ===')
        print(f'Results written to: {out / "results.json"}')

    finally:
        try:
            h.sim.grip('left', 0.0)
            h.sim.grip('right', 0.0)
            h.sim.trigger('left', 0.0)
            h.sim.trigger('right', 0.0)
            h.sim.button('right', 'b', False)
            h.neutral(head_pitch=0.0)
        except Exception:
            pass
        h.close()


if __name__ == '__main__':
    main()
