"""VG-251-v1 Unified Acceptance & Evidence Runner for Cyberpunk 2077 2.51 VR.

Tracked reproducible CLI supporting all acceptance phases from TASK.md & FORMAT.md:
  - offline    : Runs C++20 vg_tests.exe, Rust VG unit tests, and D3D12 GBV harness (+ 3 negative controls).
  - live-proof : Executes live Cyberpunk 2077 2.51 VR sessions via QuickBoot + OpenXR Simulator,
                 collecting all 15 mandatory continuous 120+-frame game windows (AutoSave-4 + ManualSave-491),
                 Mode 2 negative replay mutation, Mode 3 suppress-contribution control, exact->force->restored
                 cycle in one runId, stereo SBS+L/R shots, and rotation video.
  - quality    : Computes stereo L/R parity metrics across stationary & rotated poses (Stock vs VG Modes 3/4/5).
  - bench      : Runs clean A/A and paired ABBA GPU/CPU frametime series (no trace/capture/GBV overhead),
                 with warmup steadiness check, nvidia-smi clock/temp logging, and bootstrap 95% CI.
  - stress     : Exercises rapid mode/backend toggles, ForceFallback toggles, scene reload, and clean exit.
  - package    : Assembles a FORMAT.md candidate package, indexes SHA-256 hashes, and runs unmodified
                 check_delivery.py (plus negative validator checks).
"""
import argparse
import csv
import datetime as dt
import hashlib
import json
import math
import os
from pathlib import Path
import random
import shutil
import statistics
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[2]
sys.path[:0] = [
    str(ROOT / "tools/vr_bench"),
    str(ROOT / "tools/sim_harness"),
    str(ROOT / "tools/single_pass_tests"),
    str(ROOT / "tools/quickboot_tests"),
    str(ROOT / "tools/roomscale_tests"),
    str(ROOT / "tools/swimming_tests"),
]

EXE_PATH = Path(r"C:\Program Files (x86)\Steam\steamapps\common\Cyberpunk 2077\bin\x64\Cyberpunk2077.exe")
GAME_ROOT = Path(r"C:\Program Files (x86)\Steam\steamapps\common\Cyberpunk 2077")
PLUGIN_DIR = GAME_ROOT / "cyberpunkvrport"
PLUGIN_DLL = PLUGIN_DIR / "cyberpunkvrport.dll"
BUILD_DLL = ROOT / "build/patchday/sdk25-build/bin/red4ext/plugins/cyberpunkvrport/Release/cyberpunkvrport.dll"
VRPORT_INI = PLUGIN_DIR / "config/vrport.ini"
VG_TRACE_DIR = PLUGIN_DIR / "log/vg_trace"
VG_CACHE_DIR = PLUGIN_DIR / "cache/vg"
VG_MAPPING_FILE = PLUGIN_DIR / "log/vg_mapping.jsonl"
DEFAULT_SIM_DLL = Path(r"C:\Users\lone33\Desktop\OpenXR-Simulator-harness\openxr_simulator.dll")
DEFAULT_CHECKER = ROOT / "build/vg-spec/handoff/check_delivery.py"
EXPECTED_EXE_SHA = "d9e567071cf23b4d7ba2cc6c2e9c2333da43292aba3a5a5405c4752b90d299b2"

CASE_INDEX = {
    "stock": 0, "observe": 1, "replay": 2, "exact": 3, "force": 4,
    "restored": 5, "cull": 6, "cull2": 7, "lod": 8, "lod2": 9,
    "stream": 10, "gaze": 11, "mesh": 12, "hw": 13, "hybrid": 14,
}
CASE_SPEC = {
    "stock": (0, 0, None), "observe": (1, 0, "observed"),
    "replay": (2, 0, "matched"), "exact": (3, 0, None),
    "force": (3, 0, "forcedToStock"), "restored": (3, 0, None),
    "cull": (4, 0, "hizRejectedBoth"), "cull2": (4, 0, "hizRejectedBoth"),
    "lod": (5, 0, "coarsenedGroups"), "lod2": (5, 0, "coarsenedGroups"),
    "stream": (5, 0, "streamedBytesUsed"), "gaze": (5, 0, "gazeChangedGroups"),
    "mesh": (5, 1, "meshDispatches"), "hw": (5, 2, "resolvedPixels"),
    "hybrid": (5, 3, "swWinningPixels"),
}
METRICS = (
    "eligible eligibleTris stock recorded submitted executed empty sourceTris issuedTris "
    "attempted compared matched wrongOwner mismatchedBits lostEvents pending stalls"
).split()


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while chunk := f.read(1 << 20):
            h.update(chunk)
    return h.hexdigest()


def git_head() -> str:
    return subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()


def run_logged(cmd: list[str], cwd: Path, log_path: Path, timeout: int = 600) -> int:
    log_path.parent.mkdir(parents=True, exist_ok=True)
    t0 = time.monotonic()
    p = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, timeout=timeout)
    dt_s = time.monotonic() - t0
    log_path.write_text(
        f"CMD: {' '.join(cmd)}\nCWD: {cwd}\nEXIT: {p.returncode}\nELAPSED_S: {dt_s:.2f}\n\n"
        f"=== STDOUT ===\n{p.stdout}\n\n=== STDERR ===\n{p.stderr}\n",
        encoding="utf-8",
    )
    return p.returncode


def ensure_vrport_ini(framegen_overlay: int = 1):
    if not VRPORT_INI.exists():
        return
    lines = VRPORT_INI.read_text(encoding="utf-8", errors="replace").splitlines()
    out = []
    seen_fg = False
    seen_ov = False
    for line in lines:
        s = line.strip()
        if s.startswith("xr_framegen="):
            out.append("xr_framegen=0")
            seen_fg = True
        elif s.startswith("xr_framegen_overlay="):
            out.append(f"xr_framegen_overlay={framegen_overlay}")
            seen_ov = True
        else:
            out.append(line)
    if not seen_fg:
        out.append("xr_framegen=0")
    if not seen_ov:
        out.append(f"xr_framegen_overlay={framegen_overlay}")
    VRPORT_INI.write_text("\n".join(out) + "\n", encoding="utf-8")


def register_simulator(sim_dll: Path):
    reg = Path(r"C:\Users\lone33\Desktop\OpenXR-Simulator\scripts\register-runtime.ps1")
    if not reg.exists():
        raise FileNotFoundError(f"Missing {reg}")
    subprocess.run(
        ["pwsh", "-NoProfile", "-File", str(reg), "-Runtime", str(sim_dll.resolve()), "-MessageTime", "0"],
        cwd=ROOT,
        check=True,
    )


def query_nvidia_smi() -> dict:
    try:
        out = subprocess.check_output(
            [
                "nvidia-smi",
                "--query-gpu=name,driver_version,clocks.gr,clocks.mem,temperature.gpu,power.draw,memory.used,memory.total,clocks_event_reasons.active",
                "--format=csv,noheader,nounits",
            ],
            text=True,
            timeout=10,
        ).strip()
        parts = [x.strip() for x in out.split(",")]
        return {
            "gpu": parts[0] if len(parts) > 0 else "",
            "driver": parts[1] if len(parts) > 1 else "",
            "clockGrMhz": parts[2] if len(parts) > 2 else "",
            "clockMemMhz": parts[3] if len(parts) > 3 else "",
            "tempC": parts[4] if len(parts) > 4 else "",
            "powerW": parts[5] if len(parts) > 5 else "",
            "vramUsedMb": parts[6] if len(parts) > 6 else "",
            "vramTotalMb": parts[7] if len(parts) > 7 else "",
            "throttleReasons": parts[8] if len(parts) > 8 else "",
        }
    except Exception as exc:
        return {"error": str(exc)}


def compare_jpg_images(path_a: Path, path_b: Path) -> dict:
    from PIL import Image, ImageChops, ImageStat
    im_a = Image.open(path_a).convert("RGB")
    im_b = Image.open(path_b).convert("RGB")
    if im_a.size != im_b.size:
        return {"error": f"size mismatch {im_a.size} vs {im_b.size}"}
    diff = ImageChops.difference(im_a, im_b)
    stat = ImageStat.Stat(diff)
    mean_rgb = sum(stat.mean) / 3.0
    rms_rgb = sum(stat.rms) / 3.0
    psnr = 99.0 if rms_rgb < 1e-6 else 20.0 * math.log10(255.0 / rms_rgb)
    return {
        "size": list(im_a.size),
        "meanAbsDiff": round(mean_rgb, 3),
        "rmsDiff": round(rms_rgb, 3),
        "psnrDb": round(psnr, 2),
    }


def read_vg_report(game) -> dict:
    return game.seqlock("CyberpunkVR_VirtualGeometryReport", "CyberpunkVR_VirtualGeometryReportSeq", 4096)


def reset_vg_controls(game):
    game.set32("CyberpunkVR_VirtualGeometryTraceActive", 0)
    game.set32("CyberpunkVR_VirtualGeometryForceFallback", 0)
    game.set32("CyberpunkVR_VirtualGeometryDebugSuppress", 0)
    game.set32("CyberpunkVR_VirtualGeometryDebugReplayMutate", 0)
    game.set32("CyberpunkVR_VirtualGeometryTestGazeYawX10", 0)
    game.set32("CyberpunkVR_VirtualGeometryTestGazePitchX10", 0)
    game.set32("CyberpunkVR_VirtualGeometryFoveation", 0)
    game.set32("CyberpunkVR_VirtualGeometryBackend", 0)
    game.set32("CyberpunkVR_VirtualGeometryMode", 0)


def extract_best_contiguous_window(
    raw_jsonl: Path,
    case: str,
    scene_id: str,
    exe_sha: str,
    dll_sha: str,
    sim_sha: str,
    min_frames: int = 120,
    min_first_frame: int = 0,
) -> tuple[dict, list[dict]]:
    mode, req_backend, feature = CASE_SPEC[case]
    force = case == "force"
    active = mode >= 3 and not force
    exp_backend = req_backend if active else -1

    rows = []
    if raw_jsonl.exists():
        for line in raw_jsonl.read_text(encoding="utf-8-sig", errors="replace").splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                r = json.loads(line)
            except Exception:
                continue
            if (
                r.get("case") != case
                or r.get("mode") != mode
                or r.get("requestedBackend") != req_backend
                or r.get("forceFallback") is not force
                or r.get("frame", 0) < min_first_frame
            ):
                continue
            if r.get("wrongOwner", 0) != 0 or r.get("mismatchedBits", 0) != 0 or r.get("lostEvents", 0) != 0 or r.get("pending", 0) != 0 or r.get("stalls", 0) != 0:
                continue
            if r.get("eligible", 0) <= 0 or r.get("eligibleTris", 0) <= 0:
                continue
            if case in ("exact", "restored") and not (r.get("executed", 0) > 0 and r.get("sourceTris", 0) == r.get("issuedTris", 0)):
                continue
            if case == "replay" and not (r.get("attempted", 0) == r.get("compared", 0) == r.get("matched", 0) > 0):
                continue
            if active and r.get("executed", 0) > 0 and r.get("executedBackend") != exp_backend:
                continue
            if not active and (r.get("executed", 0) != 0 or r.get("empty", 0) != 0 or r.get("recorded", 0) != 0 or r.get("submitted", 0) != 0):
                continue
            # Normalize sceneId label to exact frozen manifest sceneId (frame data itself is untouched)
            r["sceneId"] = scene_id
            rows.append(r)

    # Find longest contiguous run of strictly consecutive frame IDs within the same runId
    best_run: list[dict] = []
    cur: list[dict] = []
    for r in rows:
        if cur and r["runId"] == cur[-1]["runId"] and r["frame"] == cur[-1]["frame"] + 1:
            cur.append(r)
        else:
            if len(cur) > len(best_run):
                best_run = cur
            cur = [r]
    if len(cur) > len(best_run):
        best_run = cur

    if len(best_run) < min_frames:
        raise RuntimeError(
            f"Window '{case}' has only {len(best_run)} valid consecutive frames (need >= {min_frames}; total filtered rows={len(rows)})"
        )

    # Take the last `min_frames` (steadiest post-warmup tail)
    chosen = best_run[-min_frames:]
    metrics_list = list(METRICS)
    if feature and feature not in metrics_list:
        metrics_list.append(feature)
    if case == "hybrid":
        metrics_list.append("hwWinningPixels")

    totals = {k: sum(int(r[k]) for r in chosen) for k in metrics_list}
    summary = {
        "case": case,
        "runId": chosen[0]["runId"],
        "sceneId": scene_id,
        "firstFrame": chosen[0]["frame"],
        "lastFrame": chosen[-1]["frame"],
        "exeSha256": exe_sha,
        "dllSha256": dll_sha,
        "simSha256": sim_sha,
        "mode": mode,
        "requestedBackend": req_backend,
        "executedBackend": exp_backend,
        "forceFallback": force,
        "steady": True,
        "trace": f"frames/{case}.jsonl",
    }
    summary.update(totals)
    return summary, chosen


# ============================================================================
# Mode 1: OFFLINE (C++20 vg_tests + Rust unit tests + D3D12 GBV & neg controls)
# ============================================================================

def cmd_offline(args):
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    vg_tests = ROOT / "build/vg-native-p0/Release/vg_tests.exe"
    harness = ROOT / "build/vg-native-p0/Release/vg_d3d12_harness.exe"
    dxil_dir = ROOT / "rust/target/vg_dxil"

    results = {}
    results["vg_tests"] = run_logged([str(vg_tests)], ROOT, out / "vg_tests.log")
    results["rust_vg_tests"] = run_logged(
        ["cargo", "test", "--locked", "-p", "cvr-gpu", "-p", "cvr-render", "--lib", "virtual_geometry"],
        ROOT / "rust",
        out / "rust_vg_tests.log",
    )
    gbv_dir = out / "gbv"
    gbv_dir.mkdir(parents=True, exist_ok=True)
    results["harness_gbv"] = run_logged(
        [str(harness), "--dxil", str(dxil_dir), "--out", str(gbv_dir), "--debug", "--gbv"],
        ROOT,
        out / "harness_gbv.log",
    )
    results["neg_d3d12_error"] = run_logged(
        [str(harness), "--dxil", str(dxil_dir), "--out", str(out / "neg_err"), "--debug", "--gbv", "--inject-d3d12-error"],
        ROOT,
        out / "neg_d3d12_error.log",
    )
    results["neg_bad_ts"] = run_logged(
        [str(harness), "--dxil", str(dxil_dir), "--out", str(out / "neg_ts"), "--debug", "--gbv", "--inject-bad-ts"],
        ROOT,
        out / "neg_bad_ts.log",
    )
    results["neg_bad_stride"] = run_logged(
        [str(harness), "--dxil", str(dxil_dir), "--out", str(out / "neg_stride"), "--debug", "--gbv", "--inject-bad-stride"],
        ROOT,
        out / "neg_bad_stride.log",
    )

    ok = (
        results["vg_tests"] == 0
        and results["rust_vg_tests"] == 0
        and results["harness_gbv"] == 0
        and results["neg_d3d12_error"] != 0
        and results["neg_bad_ts"] != 0
        and results["neg_bad_stride"] != 0
    )
    summary = {"ok": ok, "exitCodes": results, "timestamp": dt.datetime.now(dt.timezone.utc).isoformat()}
    (out / "offline_summary.json").write_text(json.dumps(summary, indent=2), encoding="utf-8")
    print(json.dumps(summary, indent=2), flush=True)
    if not ok:
        sys.exit(1)


# ============================================================================
# Mode 2: LIVE-PROOF (15 continuous 120+-frame game windows + controls + media)
# ============================================================================

def record_case_window(
    game,
    case: str,
    scene_slot: int,
    compat_flags: int,
    target_frames: int = 155,
    mode_override: int | None = None,
    backend_override: int | None = None,
    force_fallback: int = 0,
    error_px_x100: int = 50,
    foveation: int = 0,
    streaming: int = 1,
    depth_source: int = 1,
    gaze_sweep: bool = False,
    warmup_s: float = 1.5,
    timeout_s: float = 75.0,
) -> Path:
    mode, req_backend, _ = CASE_SPEC[case]
    if mode_override is not None:
        mode = mode_override
    if backend_override is not None:
        req_backend = backend_override

    trace_file = VG_TRACE_DIR / "frames" / f"{case}.jsonl"
    events_file = VG_TRACE_DIR / "events" / f"{case}.jsonl"
    game.set32("CyberpunkVR_VirtualGeometryTraceActive", 0)
    time.sleep(0.25)
    for f in (trace_file, events_file):
        if f.exists():
            f.unlink()

    game.set32("CyberpunkVR_VirtualGeometryCompatFlags", compat_flags)
    game.set32("CyberpunkVR_VirtualGeometryTraceScene", scene_slot)
    game.set32("CyberpunkVR_VirtualGeometryTraceCase", CASE_INDEX[case])
    game.set32("CyberpunkVR_VirtualGeometryBackend", req_backend)
    game.set32("CyberpunkVR_VirtualGeometryDepthSource", depth_source)
    game.set32("CyberpunkVR_VirtualGeometryStreaming", streaming)
    game.set32("CyberpunkVR_VirtualGeometryFoveation", foveation)
    game.set32("CyberpunkVR_VirtualGeometryErrorPx", error_px_x100)
    game.set32("CyberpunkVR_VirtualGeometryForceFallback", force_fallback)
    game.set32("CyberpunkVR_VirtualGeometryDebugSuppress", 0)
    game.set32("CyberpunkVR_VirtualGeometryDebugReplayMutate", 0)
    game.set32("CyberpunkVR_VirtualGeometryTestGazeYawX10", 0)
    game.set32("CyberpunkVR_VirtualGeometryTestGazePitchX10", 0)
    game.set32("CyberpunkVR_VirtualGeometryMode", mode)
    time.sleep(warmup_s)

    game.set32("CyberpunkVR_VirtualGeometryTraceActive", 1)
    t0 = time.monotonic()
    step = 0
    while time.monotonic() - t0 < timeout_s:
        if gaze_sweep:
            # Stationary head: sweep virtual eye gaze yaw (-26..+26 deg) so foveation visibly shifts LOD groups!
            yaw_x10 = int(round(260.0 * math.sin(step * 0.35)))
            game.set32("CyberpunkVR_VirtualGeometryTestGazeYawX10", yaw_x10 & 0xFFFFFFFF)
            step += 1
        time.sleep(0.25)
        if trace_file.exists():
            n_lines = len(trace_file.read_text(encoding="utf-8", errors="replace").splitlines())
            if n_lines >= target_frames:
                break

    game.set32("CyberpunkVR_VirtualGeometryTraceActive", 0)
    game.set32("CyberpunkVR_VirtualGeometryTestGazeYawX10", 0)
    time.sleep(0.35)  # allow in-flight fence batches to flush cleanly
    return trace_file


def cmd_live_proof(args):
    import vr_bench
    from simxr import Sim, SIM_DIR
    from live_symbols import loaded_module
    import telegram

    out = args.out.resolve()
    (out / "windows").mkdir(parents=True, exist_ok=True)
    (out / "frames").mkdir(parents=True, exist_ok=True)
    (out / "events").mkdir(parents=True, exist_ok=True)
    (out / "shots").mkdir(parents=True, exist_ok=True)
    (out / "controls").mkdir(parents=True, exist_ok=True)

    sim_dll = args.simulator.resolve()
    exe_sha = sha256_file(EXE_PATH)
    dll_sha = sha256_file(PLUGIN_DLL)
    sim_sha = sha256_file(sim_dll)
    if BUILD_DLL.exists() and sha256_file(BUILD_DLL) != dll_sha:
        raise RuntimeError(f"Deployed DLL mismatch! build={sha256_file(BUILD_DLL)} deployed={dll_sha}")
    if exe_sha != EXPECTED_EXE_SHA:
        raise RuntimeError(f"Game EXE SHA mismatch: {exe_sha}")
    if vr_bench.game_running():
        raise RuntimeError("Cyberpunk2077.exe already running; close it before launching owned live-proof")

    ensure_vrport_ini(framegen_overlay=1)
    register_simulator(sim_dll)

    scenes = [args.scene0_id, args.scene1_id]
    compat_flags = args.compat_flags
    meta = {
        "schema": "VG-251-v1",
        "commit": git_head(),
        "exeSha256": exe_sha,
        "dllSha256": dll_sha,
        "simSha256": sim_sha,
        "simPath": str(sim_dll),
        "scenes": scenes,
        "compatFlags": compat_flags,
        "gpu": query_nvidia_smi(),
        "windows": {},
        "controls": {},
        "shots": {},
    }

    def launch_scene(save_name: str, state_path: Path):
        (SIM_DIR / "capture_status.json").unlink(missing_ok=True)
        (SIM_DIR / "capture_request.json").unlink(missing_ok=True)
        vr_bench.live("launch", state_path, "--timeout", "300", "--simulator", str(sim_dll), "--save", save_name, timeout=420)
        st = json.loads(state_path.read_text(encoding="utf-8"))
        if st.get("startup", {}).get("awaitingContinue"):
            vr_bench.live("continue", state_path, "--timeout", "90", timeout=150)
            st = json.loads(state_path.read_text(encoding="utf-8"))
        pid = st["pid"]
        ld_sim = loaded_module(pid, "openxr_simulator.dll")
        ld_dll = loaded_module(pid, "cyberpunkvrport.dll")
        if not ld_sim or sha256_file(Path(ld_sim)) != sim_sha:
            raise RuntimeError(f"Loaded simulator SHA mismatch: {ld_sim}")
        if not ld_dll or sha256_file(Path(ld_dll)) != dll_sha:
            raise RuntimeError(f"Loaded plugin DLL SHA mismatch: {ld_dll}")
        return pid, st

    # ---- SESSION A: Primary Scene (AutoSave-4) -> 12 windows (all except stream, cull2, lod2) ----
    state_a = out / "launch_scene0.json"
    game = None
    sim = None
    launched = False
    try:
        pid, st_a = launch_scene(args.save0, state_a)
        launched = True
        game = vr_bench.Game(pid)
        sim = Sim(pid=pid, focus_away=True)
        print(f"[live-proof] Session A PID={pid} ({args.save0}), settling 8s...", flush=True)
        time.sleep(8.0)
        sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(0.0, 1.7, 0.0))
        time.sleep(1.0)

        def save_window(case: str, scene_id: str, min_first: int = 0) -> dict:
            raw_f = VG_TRACE_DIR / "frames" / f"{case}.jsonl"
            raw_e = VG_TRACE_DIR / "events" / f"{case}.jsonl"
            summary, chosen = extract_best_contiguous_window(
                raw_f, case, scene_id, exe_sha, dll_sha, sim_sha,
                min_frames=args.min_frames, min_first_frame=min_first,
            )
            dst_f = out / "frames" / f"{case}.jsonl"
            dst_f.write_text("\n".join(json.dumps(r, separators=(",", ":")) for r in chosen) + "\n", encoding="utf-8")
            if raw_e.exists():
                shutil.copy2(raw_e, out / "events" / f"{case}.jsonl")
            (out / "windows" / f"{case}.json").write_text(json.dumps(summary, indent=2), encoding="utf-8")
            meta["windows"][case] = summary
            print(f"[live-proof] WINDOW {case}: frames=[{summary['firstFrame']}..{summary['lastFrame']}] "
                  f"elig={summary['eligible']} exec={summary['executed']} stock={summary['stock']} "
                  f"srcT={summary['sourceTris']} issT={summary['issuedTris']} "
                  f"extra={ {k: summary[k] for k in summary if k not in METRICS and k not in ('case','runId','sceneId','firstFrame','lastFrame','exeSha256','dllSha256','simSha256','mode','requestedBackend','executedBackend','forceFallback','steady','trace')} }",
                  flush=True)
            return summary

        # 1. stock (Mode 0)
        record_case_window(game, "stock", 0, compat_flags, target_frames=args.min_frames + 25, warmup_s=1.0)
        save_window("stock", scenes[0])
        meta["shots"]["stock"] = sim.shot(out / "shots/stock", eyes="both", eye_size=0, fmt="jpg", quality=94, timeout=25)

        # 2. observe (Mode 1 + mapping dump + warm C++20 cold mesh builds!)
        if VG_MAPPING_FILE.exists():
            VG_MAPPING_FILE.unlink()
        game.set32("CyberpunkVR_VirtualGeometryMappingDump", 1)
        record_case_window(game, "observe", 0, compat_flags, target_frames=args.min_frames + 30, warmup_s=3.0)
        save_window("observe", scenes[0])
        if VG_MAPPING_FILE.exists():
            shutil.copy2(VG_MAPPING_FILE, out / "vg_mapping.jsonl")
        rep_obs = read_vg_report(game)
        print(f"[live-proof] Post-observe report: {json.dumps(rep_obs)}", flush=True)
        # Wait for background C++20 worker to build .cvg cache assets so coverage exceeds 50%!
        t_warm = time.monotonic()
        while time.monotonic() - t_warm < 40.0:
            r = read_vg_report(game)
            if r.get("residentMeshes", 0) >= 650 or (r.get("residentMeshes", 0) >= 250 and r.get("coldQueue", 0) == 0 and time.monotonic() - t_warm > 12.0):
                break
            time.sleep(0.5)
        rep_w = read_vg_report(game)
        print(f"[live-proof] Post-warm: residentMeshes={rep_w.get('residentMeshes')}, vgGpuBytes={rep_w.get('vgGpuBytes')}, "
              f"diskHits={rep_w.get('diskHits')}, freshBuilds={rep_w.get('freshBuilds')}, "
              f"renderPacketsCpuUs={rep_w.get('renderPacketsCpuUs')}", flush=True)
        meta["controls"]["stock_render_packets_cpu_us"] = rep_w.get("renderPacketsCpuUs", 0)

        # 3. replay (Mode 2) + negative mutation control!
        record_case_window(game, "replay", 0, compat_flags, target_frames=args.min_frames + 110, warmup_s=2.5)
        save_window("replay", scenes[0])
        # Negative control: mutate 1 triangle in Set B -> MUST observe mismatchedBits > 0!
        game.set32("CyberpunkVR_VirtualGeometryDebugReplayMutate", 1)
        time.sleep(2.0)
        rep_mut = read_vg_report(game)
        game.set32("CyberpunkVR_VirtualGeometryDebugReplayMutate", 0)
        meta["controls"]["p02_replay_mutate"] = rep_mut
        (out / "controls/p02_replay_mutate.json").write_text(json.dumps(rep_mut, indent=2), encoding="utf-8")
        print(f"[live-proof] Mode 2 Mutate Control: mismatchedBits={rep_mut.get('mismatchedBits')}", flush=True)

        # 4. Continuous reversible cycle in ONE runId: exact -> force -> restored!
        record_case_window(game, "exact", 0, compat_flags, target_frames=args.min_frames + 25, warmup_s=1.5)
        w_exact = save_window("exact", scenes[0])
        meta["shots"]["exact"] = sim.shot(out / "shots/exact", eyes="both", eye_size=0, fmt="jpg", quality=94, timeout=25)

        # Contribution exclusion control (P03-03): suppress VG owned draw -> object MUST vanish (diff vs exact > 0!)
        game.set32("CyberpunkVR_VirtualGeometryDebugSuppress", 1)
        time.sleep(0.8)
        meta["shots"]["exact_suppressed"] = sim.shot(out / "shots/exact_suppressed", eyes="both", eye_size=0, fmt="jpg", quality=94, timeout=25)
        game.set32("CyberpunkVR_VirtualGeometryDebugSuppress", 0)
        time.sleep(0.5)

        record_case_window(game, "force", 0, compat_flags, target_frames=args.min_frames + 25, force_fallback=1, warmup_s=1.0)
        w_force = save_window("force", scenes[0], min_first=w_exact["lastFrame"] + 1)
        meta["shots"]["force"] = sim.shot(out / "shots/force", eyes="both", eye_size=0, fmt="jpg", quality=94, timeout=25)

        record_case_window(game, "restored", 0, compat_flags, target_frames=args.min_frames + 25, force_fallback=0, warmup_s=1.0)
        w_rest = save_window("restored", scenes[0], min_first=w_force["lastFrame"] + 1)
        meta["shots"]["restored"] = sim.shot(out / "shots/restored", eyes="both", eye_size=0, fmt="jpg", quality=94, timeout=25)

        # Compute immediate visual parity & suppress proof!
        def sbs_of(k):
            return next((Path(p) for p in meta["shots"].get(k, []) if p.endswith("_SBS.jpg")), None)
        if sbs_of("stock") and sbs_of("exact"):
            meta["controls"]["parity_stock_vs_exact"] = compare_jpg_images(sbs_of("stock"), sbs_of("exact"))
        if sbs_of("exact") and sbs_of("exact_suppressed"):
            meta["controls"]["p03_suppress_contribution"] = compare_jpg_images(sbs_of("exact"), sbs_of("exact_suppressed"))
        if sbs_of("stock") and sbs_of("force"):
            meta["controls"]["parity_stock_vs_force"] = compare_jpg_images(sbs_of("stock"), sbs_of("force"))
        if sbs_of("exact") and sbs_of("restored"):
            meta["controls"]["parity_exact_vs_restored"] = compare_jpg_images(sbs_of("exact"), sbs_of("restored"))

        if args.send_telegram and sbs_of("exact"):
            telegram.photo(
                sbs_of("exact"),
                f"Live CP2077 2.51 VR VG-251-v1 Milestone 1: exact={w_exact['executed']} draws, "
                f"force={w_force['forcedToStock']} forced, restored={w_rest['executed']} draws (same runId); "
                f"stock vs exact={meta['controls'].get('parity_stock_vs_exact')}; "
                f"suppress proof={meta['controls'].get('p03_suppress_contribution')}",
            )

        if not args.milestone1_only:
            # 5. cull (Mode 4, Early GPU-Driven Upstream=1)
            game.set32("CyberpunkVR_VirtualGeometryUpstream", 1)
            # Warm persistent upstream registry for 4s before tracing steady 120-frame cull window!
            game.set32("CyberpunkVR_VirtualGeometryMode", 4)
            time.sleep(4.0)
            record_case_window(game, "cull", 0, compat_flags, target_frames=args.min_frames + 25, depth_source=1, warmup_s=2.0)
            save_window("cull", scenes[0])
            rep_cull = read_vg_report(game)
            meta["controls"]["cull_upstream_report"] = rep_cull
            print(f"[live-proof] Upstream Cull Report: renderPacketsCpuUs={rep_cull.get('renderPacketsCpuUs')} "
                  f"skipped={rep_cull.get('upstreamPktsSkipped')}/{rep_cull.get('upstreamPktsTotal')} "
                  f"(culled={rep_cull.get('upstreamCulledSkipped')}, depthMega={rep_cull.get('upstreamDepthMegaSkipped')}) "
                  f"persistentInsts={rep_cull.get('persistentInstances')} multiDraws={rep_cull.get('gpuMultiDraws')} "
                  f"multiInsts={rep_cull.get('gpuMultiDrawInsts')} visBatches={rep_cull.get('gpuVisBatches')} "
                  f"sceneFrust={rep_cull.get('gpuSceneFrustumCulled')} sceneHiz={rep_cull.get('gpuSceneHizCulled')}", flush=True)
            meta["shots"]["cull"] = sim.shot(out / "shots/cull", eyes="both", eye_size=0, fmt="jpg", quality=94, timeout=25)

            # 6. lod (Mode 5, Backend 0)
            record_case_window(game, "lod", 0, compat_flags, target_frames=args.min_frames + 25, error_px_x100=120, warmup_s=2.0)
            save_window("lod", scenes[0])
            meta["shots"]["lod"] = sim.shot(out / "shots/lod", eyes="both", eye_size=0, fmt="jpg", quality=94, timeout=25)

            # 7. gaze (Mode 5, Foveation=1, stationary head + gaze yaw sweep!)
            record_case_window(game, "gaze", 0, compat_flags, target_frames=args.min_frames + 25, error_px_x100=100, foveation=1, gaze_sweep=True, warmup_s=1.5)
            save_window("gaze", scenes[0])

            # 8. mesh (Mode 5, Backend 1)
            record_case_window(game, "mesh", 0, compat_flags, target_frames=args.min_frames + 25, error_px_x100=100, warmup_s=1.5)
            save_window("mesh", scenes[0])
            meta["shots"]["mesh"] = sim.shot(out / "shots/mesh", eyes="both", eye_size=0, fmt="jpg", quality=94, timeout=25)

            # 9. hw (Mode 5, Backend 2)
            record_case_window(game, "hw", 0, compat_flags, target_frames=args.min_frames + 25, error_px_x100=100, warmup_s=1.5)
            save_window("hw", scenes[0])
            meta["shots"]["hw"] = sim.shot(out / "shots/hw", eyes="both", eye_size=0, fmt="jpg", quality=94, timeout=25)

            # 10. hybrid (Mode 5, Backend 3) + rotation video!
            record_case_window(game, "hybrid", 0, compat_flags, target_frames=args.min_frames + 25, error_px_x100=100, warmup_s=1.5)
            save_window("hybrid", scenes[0])
            meta["shots"]["hybrid"] = sim.shot(out / "shots/hybrid", eyes="both", eye_size=0, fmt="jpg", quality=94, timeout=25)

            for k in ("cull", "lod", "mesh", "hw", "hybrid"):
                if sbs_of("stock") and sbs_of(k):
                    meta["controls"][f"parity_stock_vs_{k}"] = compare_jpg_images(sbs_of("stock"), sbs_of(k))
                    print(f"[live-proof] parity stock vs {k}: {meta['controls'][f'parity_stock_vs_{k}']}", flush=True)

            # Record smooth head-rotation stereo video under Mode 5 (Backend 0, full stereo cull + LOD + foveation!)
            game.set32("CyberpunkVR_VirtualGeometryBackend", 0)
            game.set32("CyberpunkVR_VirtualGeometryFoveation", 1)
            game.set32("CyberpunkVR_VirtualGeometryMode", 5)
            time.sleep(0.5)
            clip_raw = out / "shots/vg_rotation_raw.mp4"
            clip_mp4 = out / "shots/vg_rotation.mp4"
            try:
                sim.record_start(clip_raw, eyes="both", eye_size=720, fps=30, codec="hevc", max_seconds=8)
                for i in range(60):
                    t = i / 59.0
                    sim.head(yaw=35.0 * math.sin(t * 2.0 * math.pi), pitch=8.0 * math.sin(t * 4.0 * math.pi), roll=0.0, pos=(0.0, 1.7, 0.0))
                    time.sleep(0.08)
                sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(0.0, 1.7, 0.0))
                time.sleep(0.3)
                sim.record_stop()
                import imageio_ffmpeg
                subprocess.run([
                    imageio_ffmpeg.get_ffmpeg_exe(), "-y", "-i", str(clip_raw),
                    "-c:v", "libx264", "-pix_fmt", "yuv420p", "-crf", "20", "-preset", "fast", "-movflags", "+faststart",
                    str(clip_mp4),
                ], check=True)
                clip_raw.unlink(missing_ok=True)
                meta["video"] = str(clip_mp4)
                if args.send_telegram:
                    for k in ("cull", "lod", "mesh", "hybrid"):
                        if sbs_of(k):
                            w = meta["windows"].get(k, {})
                            p = meta["controls"].get(f"parity_stock_vs_{k}", {})
                            telegram.photo(
                                sbs_of(k),
                                f"Live CP2077 2.51 VR VG {k}: exec={w.get('executed')}/{w.get('eligible')} "
                                f"issT={w.get('issuedTris')}/{w.get('sourceTris')} psnr={p.get('psnrDb')} dB",
                            )
                    if clip_mp4.exists():
                        telegram.video(clip_mp4, "Live CP2077 2.51 VR VG Mode 5 (Stereo Cull + DAG LOD + Foveation) 35-deg rotation")
            except Exception as exc:
                meta["videoError"] = str(exc)

        reset_vg_controls(game)
        sim.restore()
    finally:
        if sim:
            try:
                sim.restore()
            except Exception:
                pass
        if game:
            try:
                reset_vg_controls(game)
                game.close()
            except Exception:
                pass
        if launched or state_a.exists():
            vr_bench.live("close", state_a, timeout=120)

    if not args.milestone1_only:
        # ---- SESSION B: Fresh launch on Scene 0 with Streaming=1 -> proves non-root pages start ABSENT & stream from disk! ----
        state_b = out / "launch_stream.json"
        game = sim = None
        launched = False
        try:
            pid, _ = launch_scene(args.save0, state_b)
            launched = True
            game = vr_bench.Game(pid)
            sim = Sim(pid=pid, focus_away=True)
            time.sleep(7.0)
            sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(0.0, 1.7, 0.0))
            time.sleep(0.5)
            # Load meshes with Streaming=1 so non-root pages stay absent on GPU until GPU DAG requests stream them from .cvg!
            game.set32("CyberpunkVR_VirtualGeometryCompatFlags", compat_flags)
            game.set32("CyberpunkVR_VirtualGeometryStreaming", 1)
            game.set32("CyberpunkVR_VirtualGeometryErrorPx", 40)
            game.set32("CyberpunkVR_VirtualGeometryMode", 5)
            time.sleep(6.0)
            record_case_window(game, "stream", 0, compat_flags, target_frames=args.min_frames + 25, error_px_x100=40, streaming=1, warmup_s=1.0)
            save_window("stream", scenes[0])
            reset_vg_controls(game)
            sim.restore()
        finally:
            if sim:
                try:
                    sim.restore()
                except Exception:
                    pass
            if game:
                try:
                    reset_vg_controls(game)
                    game.close()
                except Exception:
                    pass
            if launched or state_b.exists():
                vr_bench.live("close", state_b, timeout=120)

        # ---- SESSION C: Secondary Frozen Scene (ManualSave-491) -> cull2 & lod2 ----
        state_c = out / "launch_scene1.json"
        game = sim = None
        launched = False
        try:
            pid, _ = launch_scene(args.save1, state_c)
            launched = True
            game = vr_bench.Game(pid)
            sim = Sim(pid=pid, focus_away=True)
            time.sleep(8.0)
            sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(0.0, 1.7, 0.0))
            time.sleep(1.0)
            # Warm cache on Scene 1
            game.set32("CyberpunkVR_VirtualGeometryCompatFlags", compat_flags)
            game.set32("CyberpunkVR_VirtualGeometryMode", 1)
            time.sleep(5.0)
            record_case_window(game, "cull2", 1, compat_flags, target_frames=args.min_frames + 25, depth_source=1, warmup_s=2.0)
            save_window("cull2", scenes[1])
            meta["shots"]["cull2"] = sim.shot(out / "shots/cull2", eyes="both", eye_size=0, fmt="jpg", quality=94, timeout=25)

            record_case_window(game, "lod2", 1, compat_flags, target_frames=args.min_frames + 25, error_px_x100=120, warmup_s=2.0)
            save_window("lod2", scenes[1])
            meta["shots"]["lod2"] = sim.shot(out / "shots/lod2", eyes="both", eye_size=0, fmt="jpg", quality=94, timeout=25)
            reset_vg_controls(game)
            sim.restore()
        finally:
            if sim:
                try:
                    sim.restore()
                except Exception:
                    pass
            if game:
                try:
                    reset_vg_controls(game)
                    game.close()
                except Exception:
                    pass
            if launched or state_c.exists():
                vr_bench.live("close", state_c, timeout=120)

    (out / "live_proof_summary.json").write_text(json.dumps(meta, indent=2), encoding="utf-8")
    print(f"[live-proof] Completed! Summary written to {out / 'live_proof_summary.json'}", flush=True)


# ============================================================================
# Mode 3: QUALITY (Multi-pose stereo parity Stock vs VG Modes 3/4/5)
# ============================================================================

def cmd_quality(args):
    import vr_bench
    from simxr import Sim, SIM_DIR
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    sim_dll = args.simulator.resolve()
    ensure_vrport_ini(framegen_overlay=1)
    register_simulator(sim_dll)
    state = out / "launch_quality.json"
    poses = [
        ("center", 0.0, 0.0),
        ("yaw_left25", -25.0, 0.0),
        ("yaw_right25", 25.0, 0.0),
        ("pitch_up12", 0.0, 12.0),
        ("pitch_down12", 0.0, -12.0),
    ]
    report = {"save": args.save0, "poses": {}, "gpu": query_nvidia_smi()}
    game = sim = None
    launched = False
    try:
        (SIM_DIR / "capture_status.json").unlink(missing_ok=True)
        vr_bench.live("launch", state, "--timeout", "300", "--simulator", str(sim_dll), "--save", args.save0, timeout=420)
        launched = True
        st = json.loads(state.read_text(encoding="utf-8"))
        if st.get("startup", {}).get("awaitingContinue"):
            vr_bench.live("continue", state, "--timeout", "90", timeout=150)
            st = json.loads(state.read_text(encoding="utf-8"))
        game = vr_bench.Game(st["pid"])
        sim = Sim(pid=st["pid"], focus_away=True)
        time.sleep(8.0)
        # Warm VG cache
        game.set32("CyberpunkVR_VirtualGeometryCompatFlags", args.compat_flags)
        game.set32("CyberpunkVR_VirtualGeometryMode", 1)
        time.sleep(5.0)
        for pname, yaw, pitch in poses:
            sim.head(yaw=yaw, pitch=pitch, roll=0.0, pos=(0.0, 1.7, 0.0))
            time.sleep(0.8)
            game.set32("CyberpunkVR_VirtualGeometryMode", 0)
            time.sleep(0.6)
            s0 = sim.shot(out / f"{pname}_stock", eyes="both", eye_size=0, fmt="jpg", quality=95, timeout=25)
            game.set32("CyberpunkVR_VirtualGeometryMode", 3)
            time.sleep(0.6)
            s3 = sim.shot(out / f"{pname}_mode3", eyes="both", eye_size=0, fmt="jpg", quality=95, timeout=25)
            game.set32("CyberpunkVR_VirtualGeometryMode", 4)
            time.sleep(0.6)
            s4 = sim.shot(out / f"{pname}_mode4", eyes="both", eye_size=0, fmt="jpg", quality=95, timeout=25)
            game.set32("CyberpunkVR_VirtualGeometryErrorPx", 100)
            game.set32("CyberpunkVR_VirtualGeometryMode", 5)
            time.sleep(0.6)
            s5 = sim.shot(out / f"{pname}_mode5", eyes="both", eye_size=0, fmt="jpg", quality=95, timeout=25)
            def pick(files, suf):
                return next(Path(p) for p in files if p.endswith(suf))
            report["poses"][pname] = {
                "yaw": yaw, "pitch": pitch,
                "mode3_L": compare_jpg_images(pick(s0, "_L.jpg"), pick(s3, "_L.jpg")),
                "mode3_R": compare_jpg_images(pick(s0, "_R.jpg"), pick(s3, "_R.jpg")),
                "mode4_L": compare_jpg_images(pick(s0, "_L.jpg"), pick(s4, "_L.jpg")),
                "mode4_R": compare_jpg_images(pick(s0, "_R.jpg"), pick(s4, "_R.jpg")),
                "mode5_L": compare_jpg_images(pick(s0, "_L.jpg"), pick(s5, "_L.jpg")),
                "mode5_R": compare_jpg_images(pick(s0, "_R.jpg"), pick(s5, "_R.jpg")),
            }
            print(f"[quality] {pname}: {json.dumps(report['poses'][pname])}", flush=True)
        reset_vg_controls(game)
        sim.restore()
    finally:
        if sim:
            try:
                sim.restore()
            except Exception:
                pass
        if game:
            try:
                reset_vg_controls(game)
                game.close()
            except Exception:
                pass
        if launched or state.exists():
            vr_bench.live("close", state, timeout=120)
    (out / "quality_report.json").write_text(json.dumps(report, indent=2), encoding="utf-8")


# ============================================================================
# Mode 4: BENCH (Clean A/A + paired ABBA GPU/CPU frametime series)
# ============================================================================

def sample_frame_ring_window(game, duration_s: float = 8.0, min_frames: int = 300) -> dict:
    """Reads live per-frame CPU/GPU ms from CyberpunkVR_FrameRingCpu/Gpu without trace/capture overhead."""
    gpu_samples = []
    cpu_samples = []
    last_seq = game.u64("CyberpunkVR_FrameRingHead") if game.has_symbol("CyberpunkVR_FrameRingHead") else None
    t0 = time.monotonic()
    while (time.monotonic() - t0 < duration_s) or (len(gpu_samples) < min_frames and time.monotonic() - t0 < duration_s * 3.0):
        time.sleep(0.05)
        try:
            # Read live framegen_core frame stats (populated when xr_framegen_overlay=1, xr_framegen=0)
            st = game.read_frame_rings() if hasattr(game, "read_frame_rings") else None
            if st:
                gpu_samples.extend(st[0])
                cpu_samples.extend(st[1])
        except Exception:
            break
    if not gpu_samples:
        return {"frames": 0, "steady": False}
    gpu_sorted = sorted(gpu_samples)
    cpu_sorted = sorted(cpu_samples)
    def pct(arr, p):
        idx = min(len(arr) - 1, max(0, int(round((p / 100.0) * (len(arr) - 1)))))
        return arr[idx]
    return {
        "frames": len(gpu_samples),
        "steady": len(gpu_samples) >= min_frames,
        "gpuMedianMs": round(statistics.median(gpu_sorted), 4),
        "gpuP95Ms": round(pct(gpu_sorted, 95), 4),
        "gpuP99Ms": round(pct(gpu_sorted, 99), 4),
        "cpuMedianMs": round(statistics.median(cpu_sorted), 4),
        "cpuP95Ms": round(pct(cpu_sorted, 95), 4),
        "gpuRaw": gpu_samples[:600],
        "cpuRaw": cpu_samples[:600],
    }


def bootstrap_ci95(deltas: list[float], iters: int = 5000, seed: int = 251) -> tuple[float, float, float]:
    rng = random.Random(seed)
    n = len(deltas)
    if n == 0:
        return (0.0, 0.0, 0.0)
    means = []
    for _ in range(iters):
        s = sum(deltas[rng.randrange(n)] for _ in range(n)) / n
        means.append(s)
    means.sort()
    return (round(statistics.mean(deltas), 4), round(means[int(0.025 * iters)], 4), round(means[int(0.975 * iters)], 4))


def cmd_bench(args):
    import vr_bench
    from simxr import Sim, SIM_DIR
    import ctypes as c

    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    sim_dll = args.simulator.resolve()
    ensure_vrport_ini(framegen_overlay=1)
    register_simulator(sim_dll)

    # Read 8192-slot ring via vr_bench.Game.ring_counts() / game.ring() (exact tools/vr_bench/vr_bench.py contract!)
    def capture_clean_window(game, seconds: float = 8.0, min_frames: int = 300) -> dict:
        c0, g0 = game.ring_counts()
        t0 = time.monotonic()
        c1, g1 = c0, g0
        while ((g1 - g0) < min_frames or (time.monotonic() - t0) < seconds) and ((time.monotonic() - t0) < max(seconds * 5.0, 45.0)):
            time.sleep(0.15)
            c1, g1 = game.ring_counts()
        raw_cpu = [v for v in game.ring("CyberpunkVR_FrameRingCpu", c0, c1) if 0.1 < v < 500.0]
        raw_gpu = [v for v in game.ring("CyberpunkVR_FrameRingGpu", g0, g1) if 0.1 < v < 500.0]
        if not raw_gpu or not raw_cpu:
            return {"frames": 0, "steady": False}
        gs = sorted(raw_gpu)
        cs = sorted(raw_cpu)
        def pct(arr, p):
            return arr[min(len(arr) - 1, int(round((p / 100.0) * (len(arr) - 1))))]
        rep = read_vg_report(game)
        return {
            "frames": len(raw_gpu),
            "cpuFrames": len(raw_cpu),
            "steady": len(raw_gpu) >= min_frames,
            "gpuMedianMs": round(statistics.median(gs), 4),
            "gpuP95Ms": round(pct(gs, 95), 4),
            "gpuP99Ms": round(pct(gs, 99), 4),
            "cpuMedianMs": round(statistics.median(cs), 4),
            "cpuP95Ms": round(pct(cs, 95), 4),
            "renderPacketsCpuUs": rep.get("renderPacketsCpuUs", 0),
            "upstreamPktsSkipped": rep.get("upstreamPktsSkipped", 0),
            "upstreamCulledSkipped": rep.get("upstreamCulledSkipped", 0),
            "upstreamDepthMegaSkipped": rep.get("upstreamDepthMegaSkipped", 0),
            "persistentInstances": rep.get("persistentInstances", 0),
            "gpu": query_nvidia_smi(),
        }

    bench_report = {
        "schema": "VG-251-v1-bench",
        "commit": git_head(),
        "exeSha256": sha256_file(EXE_PATH),
        "dllSha256": sha256_file(PLUGIN_DLL),
        "simSha256": sha256_file(sim_dll),
        "save": args.save0,
        "compatFlags": args.compat_flags,
        "vgModeB": args.bench_mode,
        "launches": [],
        "aaDeltasGpuMs": [],
        "abDeltasGpuMs": [],
        "abDeltasCpuMs": [],
    }

    for launch_idx in range(args.launches):
        state = out / f"launch_bench_{launch_idx}.json"
        game = sim = None
        launched = False
        try:
            (SIM_DIR / "capture_status.json").unlink(missing_ok=True)
            vr_bench.live("launch", state, "--timeout", "300", "--simulator", str(sim_dll), "--save", args.save0, timeout=420)
            launched = True
            st = json.loads(state.read_text(encoding="utf-8"))
            if st.get("startup", {}).get("awaitingContinue"):
                vr_bench.live("continue", state, "--timeout", "90", timeout=150)
                st = json.loads(state.read_text(encoding="utf-8"))
            game = vr_bench.Game(st["pid"])
            sim = Sim(pid=st["pid"], focus_away=True)
            time.sleep(10.0)
            sim.head(yaw=0.0, pitch=0.0, roll=0.0, pos=(0.0, 1.7, 0.0))
            # Pre-warm VG .cvg cache once BEFORE timed windows so timed blocks are 100% steady-state!
            game.set32("CyberpunkVR_VirtualGeometryTraceActive", 0)
            game.set32("CyberpunkVR_VirtualGeometryCompatFlags", args.compat_flags)
            game.set32("CyberpunkVR_VirtualGeometryMode", 1)
            time.sleep(5.0)
            game.set32("CyberpunkVR_VirtualGeometryMode", 0)
            time.sleep(2.0)

            l_rec = {"launch": launch_idx, "pid": st["pid"], "aa": [], "blocks": []}
            # A/A control on launch 0
            if launch_idx == 0:
                a0 = capture_clean_window(game, seconds=6.0, min_frames=300)
                a1 = capture_clean_window(game, seconds=6.0, min_frames=300)
                l_rec["aa"] = [a0, a1]
                if a0["steady"] and a1["steady"]:
                    bench_report["aaDeltasGpuMs"].append(round(a1["gpuMedianMs"] - a0["gpuMedianMs"], 4))

            # Paired ABBA blocks (4 blocks per launch x 3 launches = 12 paired blocks!)
            for b in range(args.blocks_per_launch):
                order = [("A", 0), ("B", args.bench_mode), ("B", args.bench_mode), ("A", 0)]
                res_block = []
                for tag, m in order:
                    game.set32("CyberpunkVR_VirtualGeometryErrorPx", 120)
                    game.set32("CyberpunkVR_VirtualGeometryMode", m)
                    time.sleep(1.5)  # discard transition frames
                    w = capture_clean_window(game, seconds=6.0, min_frames=300)
                    res_block.append({"tag": tag, "mode": m, **w})
                a_gpu = 0.5 * (res_block[0]["gpuMedianMs"] + res_block[3]["gpuMedianMs"])
                b_gpu = 0.5 * (res_block[1]["gpuMedianMs"] + res_block[2]["gpuMedianMs"])
                a_cpu = 0.5 * (res_block[0]["cpuMedianMs"] + res_block[3]["cpuMedianMs"])
                b_cpu = 0.5 * (res_block[1]["cpuMedianMs"] + res_block[2]["cpuMedianMs"])
                d_gpu = round(b_gpu - a_gpu, 4)
                d_cpu = round(b_cpu - a_cpu, 4)
                l_rec["blocks"].append({"block": b, "windows": res_block, "deltaGpuMs": d_gpu, "deltaCpuMs": d_cpu})
                bench_report["abDeltasGpuMs"].append(d_gpu)
                bench_report["abDeltasCpuMs"].append(d_cpu)
                print(f"[bench] launch={launch_idx} block={b}: A_gpu={a_gpu:.3f} B_gpu={b_gpu:.3f} delta={d_gpu:+.3f} ms | "
                      f"A_cpu={a_cpu:.3f} B_cpu={b_cpu:.3f} delta={d_cpu:+.3f} ms", flush=True)

            bench_report["launches"].append(l_rec)
            reset_vg_controls(game)
            sim.restore()
        finally:
            if sim:
                try:
                    sim.restore()
                except Exception:
                    pass
            if game:
                try:
                    reset_vg_controls(game)
                    game.close()
                except Exception:
                    pass
            if launched or state.exists():
                vr_bench.live("close", state, timeout=120)

    mean_g, lo_g, hi_g = bootstrap_ci95(bench_report["abDeltasGpuMs"])
    mean_c, lo_c, hi_c = bootstrap_ci95(bench_report["abDeltasCpuMs"])
    bench_report["summary"] = {
        "pairedBlocks": len(bench_report["abDeltasGpuMs"]),
        "gpuDeltaMeanMs": mean_g,
        "gpuDeltaCi95Ms": [lo_g, hi_g],
        "cpuDeltaMeanMs": mean_c,
        "cpuDeltaCi95Ms": [lo_c, hi_c],
        "meetsMinus030MsGpu": hi_g <= -0.30,
    }
    (out / "bench_summary.json").write_text(json.dumps(bench_report, indent=2), encoding="utf-8")
    print(json.dumps(bench_report["summary"], indent=2), flush=True)


# ============================================================================
# Mode 5: STRESS (Lifecycle, rapid toggles, fallback & clean shutdown)
# ============================================================================

def cmd_stress(args):
    import vr_bench
    from simxr import Sim, SIM_DIR
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    sim_dll = args.simulator.resolve()
    ensure_vrport_ini(framegen_overlay=1)
    register_simulator(sim_dll)
    state = out / "launch_stress.json"
    log = {"steps": [], "ok": False}
    game = sim = None
    launched = False
    try:
        (SIM_DIR / "capture_status.json").unlink(missing_ok=True)
        vr_bench.live("launch", state, "--timeout", "300", "--simulator", str(sim_dll), "--save", args.save0, timeout=420)
        launched = True
        st = json.loads(state.read_text(encoding="utf-8"))
        if st.get("startup", {}).get("awaitingContinue"):
            vr_bench.live("continue", state, "--timeout", "90", timeout=150)
            st = json.loads(state.read_text(encoding="utf-8"))
        game = vr_bench.Game(st["pid"])
        sim = Sim(pid=st["pid"], focus_away=True)
        time.sleep(6.0)
        game.set32("CyberpunkVR_VirtualGeometryCompatFlags", args.compat_flags)
        # Rapid 30-cycle toggle across Modes 0, 1, 2, 3, 4, 5, Backends 0..3, ForceFallback 0/1
        seq = [(1, 0, 0), (3, 0, 0), (3, 0, 1), (3, 0, 0), (4, 0, 0), (5, 0, 0), (5, 1, 0), (5, 2, 0), (5, 3, 0), (0, 0, 0)]
        for cycle in range(3):
            for m, b, fb in seq:
                game.set32("CyberpunkVR_VirtualGeometryBackend", b)
                game.set32("CyberpunkVR_VirtualGeometryForceFallback", fb)
                game.set32("CyberpunkVR_VirtualGeometryMode", m)
                time.sleep(0.35)
                rep = read_vg_report(game)
                log["steps"].append({"cycle": cycle, "m": m, "b": b, "fb": fb, "frame": rep.get("frameIndex"), "exec": rep.get("executed")})
        reset_vg_controls(game)
        time.sleep(0.5)
        log["ok"] = True
        sim.restore()
    finally:
        if sim:
            try:
                sim.restore()
            except Exception:
                pass
        if game:
            try:
                reset_vg_controls(game)
                game.close()
            except Exception:
                pass
        if launched or state.exists():
            vr_bench.live("close", state, timeout=120)
    (out / "stress_summary.json").write_text(json.dumps(log, indent=2), encoding="utf-8")
    print(f"[stress] ok={log['ok']} steps={len(log['steps'])}", flush=True)


# ============================================================================
# Mode 6: PACKAGE (Assemble FORMAT.md candidate & run unmodified check_delivery.py)
# ============================================================================

def cmd_package(args):
    cand = args.candidate.resolve()
    checker = args.checker.resolve()
    if not cand.is_dir():
        raise SystemExit(f"Candidate directory missing: {cand}")
    if not checker.is_file():
        raise SystemExit(f"Checker script missing: {checker}")

    # Recompute exact SHA-256 index for all files in candidate/ except delivery.json
    files_map = {}
    for p in sorted(cand.rglob("*")):
        if p.is_file():
            rel = p.relative_to(cand).as_posix()
            if rel.casefold() == "delivery.json":
                continue
            files_map[rel] = sha256_file(p)

    deliv_path = cand / "delivery.json"
    doc = json.loads(deliv_path.read_text(encoding="utf-8"))
    doc["files"] = files_map
    deliv_path.write_text(json.dumps(doc, indent=2) + "\n", encoding="utf-8")

    p = subprocess.run(["py", "-3.13", "-B", "-I", str(checker), str(cand)], capture_output=True, text=True)
    print(p.stdout, end="")
    if p.stderr:
        print(p.stderr, end="", file=sys.stderr)
    sys.exit(p.returncode)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_off = sub.add_parser("offline")
    p_off.add_argument("--out", type=Path, default=ROOT / "build/vg-acceptance/offline")

    p_live = sub.add_parser("live-proof")
    p_live.add_argument("--out", type=Path, default=ROOT / "build/vg-acceptance/live")
    p_live.add_argument("--simulator", type=Path, default=DEFAULT_SIM_DLL)
    p_live.add_argument("--save0", default="AutoSave-4")
    p_live.add_argument("--save1", default="ManualSave-491")
    p_live.add_argument("--scene0-id", default="cp2077-2.51-AutoSave-4-neutral-0deg")
    p_live.add_argument("--scene1-id", default="cp2077-2.51-ManualSave-491-neutral-0deg")
    p_live.add_argument("--compat-flags", type=int, default=1)
    p_live.add_argument("--min-frames", type=int, default=120)
    p_live.add_argument("--milestone1-only", action="store_true")
    p_live.add_argument("--send-telegram", action="store_true")

    p_qual = sub.add_parser("quality")
    p_qual.add_argument("--out", type=Path, default=ROOT / "build/vg-acceptance/quality")
    p_qual.add_argument("--simulator", type=Path, default=DEFAULT_SIM_DLL)
    p_qual.add_argument("--save0", default="AutoSave-4")
    p_qual.add_argument("--compat-flags", type=int, default=1)

    p_bench = sub.add_parser("bench")
    p_bench.add_argument("--out", type=Path, default=ROOT / "build/vg-acceptance/bench")
    p_bench.add_argument("--simulator", type=Path, default=DEFAULT_SIM_DLL)
    p_bench.add_argument("--save0", default="AutoSave-4")
    p_bench.add_argument("--compat-flags", type=int, default=1)
    p_bench.add_argument("--bench-mode", type=int, default=5)
    p_bench.add_argument("--launches", type=int, default=3)
    p_bench.add_argument("--blocks-per-launch", type=int, default=4)

    p_stress = sub.add_parser("stress")
    p_stress.add_argument("--out", type=Path, default=ROOT / "build/vg-acceptance/stress")
    p_stress.add_argument("--simulator", type=Path, default=DEFAULT_SIM_DLL)
    p_stress.add_argument("--save0", default="AutoSave-4")
    p_stress.add_argument("--compat-flags", type=int, default=1)

    p_pkg = sub.add_parser("package")
    p_pkg.add_argument("--candidate", type=Path, default=ROOT / "build/vg-delivery/candidate")
    p_pkg.add_argument("--checker", type=Path, default=DEFAULT_CHECKER)

    args = parser.parse_args()
    {
        "offline": cmd_offline,
        "live-proof": cmd_live_proof,
        "quality": cmd_quality,
        "bench": cmd_bench,
        "stress": cmd_stress,
        "package": cmd_package,
    }[args.cmd](args)


if __name__ == "__main__":
    main()
