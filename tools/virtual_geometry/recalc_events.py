"""Independent Primary-Event Recalculator & Ownership Verifier for VG-251-v1 (FORMAT.md).

Reads primary per-range GPU-completed event records (`events/<case>.jsonl`) and independently
recomputes per-frame ownership, triangle counts, and duplicate-owner invariants, cross-checking
against `frames/<case>.jsonl` and `windows/<case>.json`.
"""
import argparse
import json
from pathlib import Path
import sys


def verify_case(events_path: Path, frames_path: Path, window_path: Path | None = None) -> dict:
    frames_by_id: dict[int, dict] = {}
    with frames_path.open("r", encoding="utf-8-sig") as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            r = json.loads(line)
            frames_by_id[int(r["frame"])] = r

    recalc: dict[int, dict] = {}
    owners_per_range: dict[tuple[int, int], set[str]] = {}
    total_events = 0
    capped = False

    with events_path.open("r", encoding="utf-8-sig") as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            e = json.loads(line)
            total_events += 1
            fr = int(e["frame"])
            if fr not in frames_by_id:
                continue
            sub_id = int(e["subId"])
            range_id = int(e["rangeId"])
            owner = str(e["owner"])
            elig_t = int(e["eligTris"])
            iss_t = int(e["issuedTris"])

            key = (sub_id, range_id)
            owners_per_range.setdefault(key, set()).add(owner)

            acc = recalc.setdefault(
                fr,
                {
                    "eligible": 0,
                    "eligibleTris": 0,
                    "stock": 0,
                    "executed": 0,
                    "empty": 0,
                    "sourceTris": 0,
                    "issuedTris": 0,
                    "matched": 0,
                    "wrongOwner": 0,
                },
            )
            acc["eligible"] += 1
            acc["eligibleTris"] += elig_t
            if owner == "vg_executed":
                acc["executed"] += 1
                acc["sourceTris"] += elig_t
                acc["issuedTris"] += iss_t
            elif owner == "vg_empty":
                acc["empty"] += 1
            elif owner == "replay_matched":
                acc["stock"] += 1
                acc["matched"] += 1
            else:
                acc["stock"] += 1

    # Detect any second owner on the same (subId, rangeId)
    duplicate_owners = sum(1 for s in owners_per_range.values() if len(s) > 1)
    if total_events >= 200_000:
        capped = True

    compared_frames = 0
    exact_frame_matches = 0
    mismatches = []
    for fr in sorted(recalc):
        ref = frames_by_id[fr]
        got = recalc[fr]
        # Skip partial boundary frame if the 200k event cap truncated mid-frame
        if capped and got["eligible"] < int(ref["eligible"]):
            continue
        compared_frames += 1
        diffs = {}
        for k in ("eligible", "eligibleTris", "stock", "executed", "empty", "sourceTris", "issuedTris"):
            if int(ref[k]) != int(got[k]):
                diffs[k] = {"frameJsonl": int(ref[k]), "recalcEvents": int(got[k])}
        if diffs:
            mismatches.append({"frame": fr, "diffs": diffs})
        else:
            exact_frame_matches += 1

    win_ok = True
    if window_path and window_path.exists():
        w = json.loads(window_path.read_text(encoding="utf-8-sig"))
        for k in ("eligible", "eligibleTris", "stock", "executed", "empty", "sourceTris", "issuedTris"):
            fsum = sum(int(r[k]) for r in frames_by_id.values())
            if int(w[k]) != fsum:
                win_ok = False
                mismatches.append({"windowSumMismatch": k, "window": int(w[k]), "framesSum": fsum})

    ok = (compared_frames > 0) and (duplicate_owners == 0) and (len(mismatches) == 0) and win_ok
    return {
        "ok": ok,
        "eventsPath": str(events_path),
        "framesPath": str(frames_path),
        "totalEventsRead": total_events,
        "eventLogCappedAt200k": capped,
        "comparedFullFrames": compared_frames,
        "exactFrameMatches": exact_frame_matches,
        "duplicateRangeOwners": duplicate_owners,
        "windowMatchesFramesSum": win_ok,
        "mismatches": mismatches[:10],
    }


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--events", type=Path, required=True)
    p.add_argument("--frames", type=Path, required=True)
    p.add_argument("--window", type=Path, default=None)
    args = p.parse_args()
    res = verify_case(args.events, args.frames, args.window)
    print(json.dumps(res, indent=2))
    sys.exit(0 if res["ok"] else 1)


if __name__ == "__main__":
    main()
