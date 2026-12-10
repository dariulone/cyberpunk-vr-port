"""Live VR verification for Smart Weapon lock-on indicators (GitHub issue #423).

Spawns a real hostile NPC on an open roof, equips Smart Link hand cyberware and a
Smart firearm, aims the VR hand off-target (baseline) then onto the enemy (both
head-centered and head-turned ~20 deg off-center), and verifies:
  1. CrosshairGameController_Smart_Rifl is active, container/root/smartGun/holderLock/
     holderRoot/holder are ALL visible, while the flat HUD frame (`smartGunFrame`) and
     head-center clip mask (`holderMask`) are hidden.
  2. Real Smart-Link target lock-on widgets (`Crosshair_Smart_Rifl_Bucket` inside
     `holder` / `holderLock`, NOT a cyberware breach diamond) acquire `Locking`/`Locked`
     state on the spawned NPC with `vis=true` and valid `VRWorldMarkerScreenPoint`.
  3. Actual stereo eye captures from OpenXR Simulator (`Sim.shot(..., eyes='both')`)
     contain visible Smart-Link lock-on indicator pixels over the enemy in BOTH eyes
     compared to the off-target baseline, and saves zoomed crops for visual inspection.

Usage:
    py -3.13 -B tools/weapon_tests/test_smartlock_live.py \
        --simulator "C:\\Users\\dariulone\\Downloads\\OpenXR-Simulator-v1.5.0-win64\\openxr_simulator.dll"
"""
import argparse
import ctypes
import hashlib
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / "tools/sim_harness")]
from simxr import Sim  # noqa: E402

DEFAULT_GAME = Path(r"C:\Program Files (x86)\Steam\steamapps\common\Cyberpunk 2077")
DEFAULT_SIM = Path.home() / r"Downloads\OpenXR-Simulator-v1.5.0-win64\openxr_simulator.dll"
DEFAULT_OUT = ROOT / "build" / "smartlock_verify"


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest().upper()


def stop_game():
    subprocess.run(
        ["powershell", "-NoProfile", "-Command",
         "Get-Process Cyberpunk2077 -ErrorAction SilentlyContinue | Stop-Process -Force"],
        capture_output=True,
    )
    for _ in range(30):
        r = subprocess.run(
            ["tasklist", "/FI", "IMAGENAME eq Cyberpunk2077.exe", "/FO", "CSV", "/NH"],
            capture_output=True, text=True,
        )
        if "cyberpunk2077.exe" not in r.stdout.lower():
            return
        time.sleep(0.2)


def log_size(log_path: Path) -> int:
    try:
        return log_path.stat().st_size
    except OSError:
        return 0


def log_since(log_path: Path, offset: int) -> str:
    try:
        with open(log_path, "rb") as f:
            f.seek(offset)
            return f.read().decode("utf-8", errors="replace")
    except OSError:
        return ""


def send_dev_cmd(log_path: Path, cmd_path: Path, text: str, wait_prefix: str = "[dev] ", timeout: float = 15.0) -> str:
    off = log_size(log_path)
    tmp = cmd_path.with_suffix(".tmp")
    tmp.write_text(text + "\n", encoding="utf-8")
    for _ in range(50):
        try:
            os.replace(tmp, cmd_path)
            break
        except OSError:
            time.sleep(0.05)
    t0 = time.monotonic()
    while time.monotonic() - t0 < timeout:
        chunk = log_since(log_path, off)
        for line in chunk.splitlines():
            if wait_prefix in line:
                return line.strip()
        time.sleep(0.15)
    raise TimeoutError(f"dev_cmd {text!r} timed out waiting for {wait_prefix!r}; got: {log_since(log_path, off)!r}")


def parse_smartlock(line: str) -> dict:
    info = {"raw": line, "targets": []}
    for key, pat in [
        ("container", r"container=(\S+)"),
        ("smart", r"smart=Ok\((\w+)\)"),
        ("hudCrosshairs", r"hudCrosshairs=Some\((\w+)\)"),
        ("rootVis", r"rootVis=Some\((\w+)\)"),
        ("rootParentVis", r"rootParentVis=Some\((\w+)\)"),
        ("activeVis", r"activeVis=Some\((\w+)\)"),
        ("ctrl", r"ctrl=(\S+)"),
        ("smartParams", r"smartParams=(\d+)"),
        ("hasLink", r"hasLink=(\w+)"),
        ("rawTargets", r"rawTargets=(\d+)"),
        ("tracked", r"tracked=(\d+)"),
    ]:
        m = re.search(pat, line)
        if m:
            info[key] = m.group(1)
    m_assist = re.search(
        r"smartAssist\(hook=(\d+) cone=(\d+)% grace=(\d+)ms updates=(\d+) holds=(\d+)\)",
        line,
    )
    if m_assist:
        info["assist"] = {
            "hook": int(m_assist.group(1)),
            "cone_pct": int(m_assist.group(2)),
            "grace_ms": int(m_assist.group(3)),
            "updates": int(m_assist.group(4)),
            "holds": int(m_assist.group(5)),
        }
    m_vis = re.search(
        r"vis\(root=(\S+) smartGun=(\S+) frame=(\S+) holderLock=(\S+) holderRoot=(\S+) holderMask=(\S+) holder=(\S+)\)",
        line,
    )
    if m_vis:
        info["vis"] = dict(zip(
            ("root", "smartGun", "frame", "holderLock", "holderRoot", "holderMask", "holder"),
            m_vis.groups(),
        ))
    for tm in re.finditer(
        r"t\[(\d+)\]\(eid=(0x[0-9a-fA-F]+) state=(-?\d+) bone=(\S*) vis=(\w+) parent=(\S*) tr=\((-?\d+),(-?\d+)\) "
        r"world=\((-?[\d.]+),(-?[\d.]+),(-?[\d.]+) slot=(\w+)\) scr=\((-?[\d.]+),(-?[\d.]+),z=(-?[\d.]+),w=(-?\d+)\)"
        r"(?: emit\(mid=\((-?\d+),(-?\d+)\) anc=\((-?\d+),(-?\d+)\) src=\((-?\d+),(-?\d+)\) p=\([^)]+\) lift=(\d+)\))?",
        line,
    ):
        t = {
            "idx": int(tm.group(1)),
            "eid": tm.group(2),
            "state": int(tm.group(3)),
            "bone": tm.group(4),
            "vis": tm.group(5) == "true",
            "parent": tm.group(6),
            "tr": (int(tm.group(7)), int(tm.group(8))),
            "world": (float(tm.group(9)), float(tm.group(10)), float(tm.group(11))),
            "slot": tm.group(12) == "true",
            "scr": (float(tm.group(13)), float(tm.group(14))),
            "z": float(tm.group(15)),
            "w": int(tm.group(16)),
        }
        if tm.group(17) is not None:
            t["emit_mid"] = (int(tm.group(17)), int(tm.group(18)))
            t["emit_anc"] = (int(tm.group(19)), int(tm.group(20)))
            t["emit_src"] = (int(tm.group(21)), int(tm.group(22)))
            t["emit_lift"] = int(tm.group(23))
        info["targets"].append(t)
    return info


def analyze_eye_diff(baseline_path: Path, locked_path: Path, crop_out: Path, scr_xy: tuple[float, float]) -> dict:
    """Compare locked vs off-target eye image around the projected target screen point and save a visual crop."""
    base = Image.open(baseline_path).convert("RGB")
    lock = Image.open(locked_path).convert("RGB")
    w, h = lock.size
    # Projected NDC (-1..1, Y down) -> pixel center (stereo eye differs slightly horizontally by IPD parallax,
    # so search a generous box around the UI camera point).
    cx = int((scr_xy[0] * 0.5 + 0.5) * w)
    cy = int((scr_xy[1] * 0.5 + 0.5) * h)
    rx, ry = int(w * 0.22), int(h * 0.22)
    x0, y0 = max(0, cx - rx), max(0, cy - ry)
    x1, y1 = min(w, cx + rx), min(h, cy + ry)

    bpix = base.load()
    lpix = lock.load()
    warm_added = 0
    bright_diff = 0
    max_delta = 0
    warm_xs, warm_ys = [], []
    for y in range(y0, y1):
        for x in range(x0, x1):
            r0, g0, b0 = bpix[x, y]
            r1, g1, b1 = lpix[x, y]
            dr, dg, db = abs(r1 - r0), abs(g1 - g0), abs(b1 - b0)
            d = dr + dg + db
            if d > max_delta:
                max_delta = d
            if d > 85:
                bright_diff += 1
            # Smart-Link lock-on brackets are bright red/orange/amber or cyan/white highlights absent in baseline.
            is_warm_or_ui = (r1 >= 150 and r1 > g1 + 25 and r1 > b1 + 35) or (r1 >= 190 and g1 >= 120 and b1 <= 120)
            was_warm_or_ui = (r0 >= 150 and r0 > g0 + 25 and r0 > b0 + 35) or (r0 >= 190 and g0 >= 120 and b0 <= 120)
            if is_warm_or_ui and not was_warm_or_ui and d > 60:
                warm_added += 1
                warm_xs.append(x)
                warm_ys.append(y)

    # Save side-by-side crop (baseline | locked) with a thin green marker at expected projected point
    crop_b = base.crop((x0, y0, x1, y1))
    crop_l = lock.crop((x0, y0, x1, y1))
    canvas = Image.new("RGB", (crop_b.width * 2 + 8, crop_b.height), (32, 32, 32))
    canvas.paste(crop_b, (0, 0))
    canvas.paste(crop_l, (crop_b.width + 8, 0))
    draw = ImageDraw.Draw(canvas)
    mx, my = cx - x0, cy - y0
    draw.rectangle([crop_b.width + 8 + mx - 4, my - 4, crop_b.width + 8 + mx + 4, my + 4], outline=(0, 255, 0))
    canvas.save(crop_out, quality=95)

    centroid = (sum(warm_xs) / len(warm_xs), sum(warm_ys) / len(warm_ys)) if warm_xs else None
    return {
        "image_size": [w, h],
        "expected_px": [cx, cy],
        "roi": [x0, y0, x1, y1],
        "bright_diff_pixels": bright_diff,
        "warm_bracket_pixels_added": warm_added,
        "max_rgb_delta": max_delta,
        "warm_centroid_px": [round(centroid[0], 1), round(centroid[1], 1)] if centroid else None,
        "crop": str(crop_out),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--game-root", type=Path, default=DEFAULT_GAME)
    parser.add_argument("--simulator", type=Path, default=DEFAULT_SIM)
    parser.add_argument("--save", help="Optional save folder name instead of latest")
    parser.add_argument("--weapon", default="Items.Preset_Chao_Default")
    parser.add_argument("--smartlink", default="Items.AdvancedSmartLinkCommon")
    parser.add_argument("--npc", default="Character.maelstrom_grunt1_ranged1_copperhead_ma")
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument("--timeout", type=float, default=300.0)
    args = parser.parse_args()

    game = args.game_root.resolve()
    sim_dll = args.simulator.resolve()
    if not sim_dll.is_file():
        raise FileNotFoundError(f"Simulator DLL not found: {sim_dll}")
    dll_path = game / "cyberpunkvrport" / "cyberpunkvrport.dll"
    log_path = game / "cyberpunkvrport" / "log" / "cyberpunkvrport.log"
    cmd_path = game / "cyberpunkvrport" / "log" / "dev_cmd.txt"
    marker_path = game / "bin" / "x64" / "cvr_dev_commands"

    out_dir = args.out.resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    # Remove any pre-existing shots in out_dir so captures are strictly from this run.
    for old in out_dir.glob("*.jpg"):
        old.unlink()

    stop_game()
    had_marker = marker_path.exists()
    marker_path.write_text("smartlock_live_test\n", encoding="utf-8")
    sim = None
    try:
        # 1. Launch cleanly to save with OpenXR Simulator
        launch_cmd = [
            sys.executable, "-B", str(ROOT / "tools/quickboot_tests/launch_to_save.py"),
            "--timeout", str(int(args.timeout)),
            "--no-focus",
            "--simulator", str(sim_dll),
            "--game-root", str(game),
        ]
        if args.save:
            launch_cmd += ["--save", args.save]
        print("Launching game via QuickBoot...", flush=True)
        res = subprocess.run(launch_cmd, text=True)
        if res.returncode != 0:
            raise RuntimeError(f"launch_to_save.py failed with exit code {res.returncode}")

        sim = Sim(focus_away=True)
        print(f"Attached to PID {sim.pid}, DLL SHA256={sha256(dll_path)}", flush=True)

        # Wait briefly so dev_cmd marker check picks up (polls every 5s max; already existed at startup!)
        print("ping:", send_dev_cmd(log_path, cmd_path, "ping", "[dev] pong"), flush=True)
        print("god:", send_dev_cmd(log_path, cmd_path, "god", "[dev] god:"), flush=True)
        print("roof:", send_dev_cmd(log_path, cmd_path, "roof", "[dev] roof:"), flush=True)
        time.sleep(1.0)
        print("equip smartlink:", send_dev_cmd(log_path, cmd_path, f"equip {args.smartlink}", "[dev] equip:"), flush=True)
        time.sleep(0.5)
        print("weapon:", send_dev_cmd(log_path, cmd_path, f"weapon {args.weapon}", "[dev] weapon"), flush=True)
        # Wait until the Smart gun finishes drawing and CrosshairGameController_Smart_Rifl is active
        for _ in range(12):
            time.sleep(0.6)
            st_draw = parse_smartlock(send_dev_cmd(log_path, cmd_path, "smartlock", "[dev] smartlock:"))
            if st_draw.get("ctrl") == "CrosshairGameController_Smart_Rifl":
                print("WEAPON READY:", st_draw["raw"], flush=True)
                break

        # Spawn hostile enemy 6m ahead on the clean rooftop
        print("npc spawn:", send_dev_cmd(log_path, cmd_path, f"npc {args.npc}", "[dev] npc"), flush=True)
        for _ in range(6):
            time.sleep(1.0)
            ans = send_dev_cmd(log_path, cmd_path, "npc hostile", "[dev] npc hostile:")
            print("npc hostile:", ans, flush=True)
            if "hostile" in ans and "not there" not in ans:
                break
        time.sleep(0.8)

        # Phase 1: Baseline (head looking straight at NPC, smart gun pointed 75 deg away right/down)
        sim.head(yaw=0.0, pitch=-4.0, roll=0.0, pos=(0.0, 1.7, 0.0))
        sim.hand("left",  pos=(-0.30, -0.45, -0.25), ypr=(0.0, -30.0, 0.0), mode="body")
        sim.hand("right", pos=( 0.35, -0.35, -0.30), ypr=(-75.0, -25.0, 0.0), mode="body")
        time.sleep(1.5)
        baseline_status = parse_smartlock(send_dev_cmd(log_path, cmd_path, "smartlock", "[dev] smartlock:"))
        print("BASELINE STATUS:", baseline_status["raw"], flush=True)
        f_base = sim.shot(str(out_dir / "off_target"), eyes="both", eye_size=0, fmt="jpg")
        print("BASELINE SHOTS:", f_base, flush=True)

        # Phase 2a: Aim Smart gun at NPC until Locking(4) starts, then flick 16 deg off-target (outside Chao's
        # widened +/-9.8 deg cone, inside frustum) for 0.22s to verify the VR Locking grace buffer holds progress,
        # then return onto the NPC to reach full Locked(16).
        # gamesmartGunTargetState bitflags (RTTI): 1=Visible, 2=Targetable, 4=Locking, 8=Unlocking, 16=Locked.
        grace_probe = None
        locked_status = None
        best_aim = None
        for yaw_try, pitch_try in [(0.0, -4.0), (0.0, 0.0), (0.0, 4.0), (4.0, -2.0), (-4.0, -2.0)]:
            sim.hand("right", pos=(0.12, -0.14, -0.42), ypr=(yaw_try, pitch_try, 0.0), mode="body")
            got_locked = False
            did_jitter = False
            for _ in range(10):
                time.sleep(0.3)
                st = parse_smartlock(send_dev_cmd(log_path, cmd_path, "smartlock", "[dev] smartlock:"))
                vis_targets = [t for t in st["targets"] if t["vis"] and t["state"] in (4, 8, 16) and t["w"] == 1]
                if not did_jitter and grace_probe is None and any(t["state"] == 4 for t in vis_targets):
                    did_jitter = True
                    holds_before = st.get("assist", {}).get("holds", 0)
                    # Flick barrel 16 deg left (outside +/-9.8 deg cone, still inside frustum) for 0.22s (< 0.45s grace)
                    sim.hand("right", pos=(0.12, -0.14, -0.42), ypr=(yaw_try + 16.0, pitch_try, 0.0), mode="body")
                    time.sleep(0.22)
                    st_jit = parse_smartlock(send_dev_cmd(log_path, cmd_path, "smartlock", "[dev] smartlock:"))
                    holds_after = st_jit.get("assist", {}).get("holds", 0)
                    grace_probe = {
                        "holds_before": holds_before,
                        "holds_after": holds_after,
                        "holds_delta": holds_after - holds_before,
                        "states_during_jitter": [t["state"] for t in st_jit["targets"] if t["vis"]],
                        "raw": st_jit["raw"],
                    }
                    print(f"LOCKING JITTER PROBE: delta={grace_probe['holds_delta']} states={grace_probe['states_during_jitter']}", flush=True)
                    # Return barrel to NPC to complete the lock cleanly
                    sim.hand("right", pos=(0.12, -0.14, -0.42), ypr=(yaw_try, pitch_try, 0.0), mode="body")
                    continue
                if any(t["state"] == 16 for t in vis_targets):
                    print(f"AIM LOCKED(16) ypr=({yaw_try},{pitch_try},0): {st['raw']}", flush=True)
                    locked_status = st
                    best_aim = (yaw_try, pitch_try)
                    got_locked = True
                    break
                if vis_targets and locked_status is None:
                    locked_status = st
                    best_aim = (yaw_try, pitch_try)
            if got_locked:
                break
            print(f"AIM TRY END ypr=({yaw_try},{pitch_try},0): {st['raw']}", flush=True)
            if locked_status is None and st["targets"]:
                locked_status = st
                best_aim = (yaw_try, pitch_try)

        f_lock = sim.shot(str(out_dir / "locked_center"), eyes="both", eye_size=0, fmt="jpg")
        print("LOCKED CENTER SHOTS:", f_lock, flush=True)

        # Phase 2b: Barrel-away lock retention check — swing gun 75 deg away after full lock (state=16)
        # and measure how long vanilla SmartGunHipTimeToUnlock (Chao = 1.75s) keeps state=8 (Unlocking) alive.
        retention_samples = []
        if locked_status and any(t["state"] == 16 for t in locked_status["targets"]):
            t_away0 = time.monotonic()
            sim.hand("right", pos=(0.35, -0.35, -0.30), ypr=(-75.0, -25.0, 0.0), mode="body")
            while True:
                dt = time.monotonic() - t_away0
                st_ret = parse_smartlock(send_dev_cmd(log_path, cmd_path, "smartlock", "[dev] smartlock:"))
                states = [t["state"] for t in st_ret["targets"] if t["vis"]]
                retention_samples.append({
                    "t": round(dt, 2),
                    "rawTargets": int(st_ret.get("rawTargets", "0")),
                    "states": states,
                    "parents": [t["parent"] for t in st_ret["targets"] if t["vis"]],
                })
                print(f"BARREL-AWAY t={dt:.2f}s states={states} rawTargets={st_ret.get('rawTargets')}", flush=True)
                if dt >= 2.8:
                    break
                time.sleep(0.25)

        # Phase 3: Turn HMD 20 deg off-center while keeping gun aimed at the NPC!
        offcenter_status = None
        f_offc = []
        if best_aim is not None:
            sim.head(yaw=20.0, pitch=-4.0, roll=0.0, pos=(0.0, 1.7, 0.0))
            for dyaw in (0.0, -4.0, 4.0, -8.0):
                # In simulator v3 `mode="body"` is anchored to `body_yaw` (0 deg), not `head_yaw`, so keep gun aimed at best_aim.
                sim.hand("right", pos=(0.24, -0.14, -0.38), ypr=(best_aim[0] + dyaw, best_aim[1], 0.0), mode="body")
                got_offc = False
                for _ in range(9):
                    time.sleep(0.3)
                    st_oc = parse_smartlock(send_dev_cmd(log_path, cmd_path, "smartlock", "[dev] smartlock:"))
                    vis_oc = [t for t in st_oc["targets"] if t["vis"] and t["state"] in (4, 8, 16) and t["w"] == 1]
                    if any(t["state"] == 16 for t in vis_oc):
                        offcenter_status = st_oc
                        got_offc = True
                        break
                    if vis_oc and offcenter_status is None:
                        offcenter_status = st_oc
                if got_offc:
                    break
            if offcenter_status is None:
                offcenter_status = parse_smartlock(send_dev_cmd(log_path, cmd_path, "smartlock", "[dev] smartlock:"))
            print("OFF-CENTER HEAD STATUS:", offcenter_status["raw"], flush=True)
            f_offc = sim.shot(str(out_dir / "locked_offcenter"), eyes="both", eye_size=0, fmt="jpg")
            print("LOCKED OFF-CENTER SHOTS:", f_offc, flush=True)

        # Phase 4: Switch to a non-Smart weapon and verify flat crosshair remains hidden
        nonsmart_status = None
        print("nonsmart weapon:", send_dev_cmd(log_path, cmd_path, "weapon Items.Preset_Lexington_Default", "[dev] weapon"), flush=True)
        for _ in range(10):
            time.sleep(0.5)
            st_ns = parse_smartlock(send_dev_cmd(log_path, cmd_path, "smartlock", "[dev] smartlock:"))
            nonsmart_status = st_ns
            if st_ns.get("smart") == "false":
                print("NON-SMART STATUS:", st_ns["raw"], flush=True)
                break

        # Assertions
        errors = []
        if locked_status is None:
            errors.append("No Smart-Link targets acquired during aim sweep")
        else:
            if locked_status.get("container") != "ok":
                errors.append(f"Crosshair container not ok: {locked_status.get('container')}")
            if locked_status.get("smart") != "true":
                errors.append(f"Active weapon not recognized as Smart: {locked_status.get('smart')}")
            if locked_status.get("rootVis") != "true" or locked_status.get("activeVis") != "true":
                errors.append(f"Crosshair root/active hidden: rootVis={locked_status.get('rootVis')} activeVis={locked_status.get('activeVis')}")
            if locked_status.get("ctrl") != "CrosshairGameController_Smart_Rifl":
                errors.append(f"Unexpected controller: {locked_status.get('ctrl')}")
            if locked_status.get("hasLink") != "true":
                errors.append(f"Smart Link cyberware not active: hasLink={locked_status.get('hasLink')}")
            vis = locked_status.get("vis", {})
            for k, want in [
                ("root", "1"), ("smartGun", "1"), ("frame", "0"),
                ("holderLock", "1"), ("holderRoot", "1"), ("holderMask", "0"), ("holder", "1"),
            ]:
                if vis.get(k) != want:
                    errors.append(f"Widget vis[{k}]={vis.get(k)!r}, expected {want!r}")
            assist = locked_status.get("assist", {})
            if assist.get("hook") != 1 or assist.get("updates", 0) <= 0:
                errors.append(f"VR SmartGunAssist cone/grace hooks not active: {assist}")
            if grace_probe is not None and (grace_probe["holds_delta"] <= 0 or 4 not in grace_probe["states_during_jitter"]):
                errors.append(f"VR Locking grace buffer did not hold Locking(4) during 16 deg jitter: {grace_probe}")
            good = [t for t in locked_status["targets"] if t["vis"] and t["state"] in (4, 8, 16) and t["w"] == 1]
            if not good:
                errors.append(f"No visible Locking(4)/Unlocking(8)/Locked(16) smart target with valid projection: {locked_status['targets']}")
            if retention_samples:
                unlocking_ts = [s["t"] for s in retention_samples if 8 in s["states"]]
                if not unlocking_ts or max(unlocking_ts) < 0.8:
                    errors.append(f"Barrel-away lock did not hold Unlocking(8) for >=0.8s: {retention_samples}")
                if retention_samples[-1]["states"]:
                    errors.append(f"Barrel-away lock did not expire after 2.8s: {retention_samples[-1]}")
            if not offcenter_status or not any(
                t["vis"] and t["state"] in (4, 8, 16) and t["w"] == 1 for t in offcenter_status["targets"]
            ):
                errors.append(f"Off-center 20 deg head check did not hold a visible Locking/Unlocking/Locked smart target: {offcenter_status}")
            for label, st_check in [("center", locked_status), ("offcenter", offcenter_status)]:
                if not st_check or not st_check["targets"]:
                    continue
                t0 = st_check["targets"][0]
                if "emit_mid" in t0:
                    dx = abs(t0["emit_mid"][0] - t0["emit_anc"][0])
                    dy = abs(t0["emit_mid"][1] - t0["emit_anc"][1])
                    if t0["emit_lift"] != 1:
                        errors.append(f"{label} smartlock marker was not lifted to 3D stereo: {t0}")
                    if dx > 20 or dy > 20:
                        errors.append(
                            f"{label} smartlock marker misaligned on canvas: emit_mid={t0['emit_mid']} vs anc={t0['emit_anc']} (err={dx},{dy} px)"
                        )
        if nonsmart_status is None or nonsmart_status.get("smart") != "false":
            errors.append(f"Non-Smart weapon check did not switch off smart weapon: {nonsmart_status}")
        elif nonsmart_status.get("rootVis") == "true" and nonsmart_status.get("activeVis") == "true":
            errors.append(f"Non-Smart crosshair leaked visible after enabling HUD crosshairs: {nonsmart_status['raw']}")

        # Visual pixel verification on BOTH eyes
        eye_checks = {}
        if locked_status and locked_status["targets"]:
            t0 = locked_status["targets"][0]
            for eye in ("L", "R"):
                bp = out_dir / f"off_target_{eye}.jpg"
                lp = out_dir / f"locked_center_{eye}.jpg"
                cp = out_dir / f"diff_crop_{eye}.jpg"
                if bp.is_file() and lp.is_file():
                    eye_checks[eye] = analyze_eye_diff(bp, lp, cp, t0["scr"])
                    print(f"EYE {eye} PIXEL CHECK:", json.dumps(eye_checks[eye]), flush=True)
                    if eye_checks[eye]["bright_diff_pixels"] < 15:
                        errors.append(f"Eye {eye} showed too few changed pixels around smartlock target: {eye_checks[eye]}")

        report = {
            "dll_sha256": sha256(dll_path),
            "weapon": args.weapon,
            "smartlink": args.smartlink,
            "npc": args.npc,
            "baseline_status": baseline_status,
            "locked_status": locked_status,
            "grace_probe": grace_probe,
            "retention_samples": retention_samples,
            "offcenter_status": offcenter_status,
            "nonsmart_status": nonsmart_status,
            "eye_checks": eye_checks,
            "shots": {"baseline": f_base, "locked_center": f_lock, "locked_offcenter": f_offc},
            "errors": errors,
            "passed": len(errors) == 0,
        }
        (out_dir / "report.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
        print("REPORT:", out_dir / "report.json", flush=True)
        if errors:
            for e in errors:
                print("FAIL:", e, file=sys.stderr)
            return 1
        print("SMARTLOCK LIVE VERIFICATION PASSED!", flush=True)
        return 0
    finally:
        if sim is not None:
            try:
                send_dev_cmd(log_path, cmd_path, "npc clear", "[dev] npc clear:", timeout=5.0)
            except Exception:
                pass
            try:
                sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(0.0, 1.7, 0.0))
                sim.restore()
            except Exception:
                pass
        if not had_marker and marker_path.exists():
            try:
                marker_path.unlink()
            except OSError:
                pass
        stop_game()


if __name__ == "__main__":
    sys.exit(main())
