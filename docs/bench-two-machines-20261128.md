# Engine single pass and the streaming-hitch fixes on two machines (2026-11-28)

The changes of 2026-11-27/28 (`docs/engine-single-pass-20261127.md`, `docs/streaming-hitches-20261128.md`) were
measured on the machine they were made on and again on a second one with a much faster GPU.

| machine | CPU | GPU | where |
|---|---|---|---|
| HOME-PC | Ryzen 7 5700X (16 threads) | RTX 3060 12 GB | the two docs above |
| this PC | Ryzen 7 5800X (16 threads), 64 GB | RTX 5070 Ti | this doc |

Both: OpenXR simulator (the head_trajectory build, Quest 3 profile), the street at the H10 entrance (HOME-PC
AutoSave-4, this PC ManualSave-491: the same start, -1432.07 / 1265.90 / 23.09), engine stereo on.

## Builds and method on this PC

- **A** = 0.2.5.9 (e1fffa87c, the release DLL), **B** = 6ad5bff75 (engine single pass + frame profiler + the two
  hitch fixes), **base** = 339457ac2 (engine single pass and the profiler, without the hitch fixes -- `hitch_bench`
  needs the profiler, which 0.2.5.9 does not have; HOME-PC's base was the same tree).
- `tools/vr_bench/builds_ab.py`: one game folder, the build's `cyberpunkvrport.dll` + `.pdb` copied in before each
  launch, `vrport.ini` with `ab_builds.BENCH_INI` and `xr_fps_cap=0` (no frame generation, OSR, AFW, foveation, VRS,
  hidden-area mask), the bench simulator as HKLM's runtime for each launch only; builds in turn A B B A.
- The first launch after the DLL changed once came up flat: the game loaded `C:\Windows\SYSTEM32\powrprof.dll`
  instead of the port's loader, so the port never started. The driver now makes a throwaway launch after every swap
  (until `log\loader-trace.txt` shows the loader ran) and checks "the port started" after every measured one.
- Resolution: the user's launcher size (`vrport-launcher.ini` 2648x2864 per eye, `custom_res=0`), the game's own
  settings as they are; and 768x832 (`custom_res=1`) to see the CPU side.

## Steady state: A against B, the user's size, no fps cap (vr_bench run, two launches each)

| trajectory | A fps | B fps | B / A |
|---|---|---|---|
| still | 68.5 (68.0 / 69.1) | 67.8 (67.7 / 68.0) | -1.0 % |
| yaw_slow | 69.5 | 68.7 | -1.2 % |
| **yaw_fast** | **63.4 (64.1 / 62.8)** | **68.0 (69.5 / 66.6)** | **+7.2 %** (1 % low 36.7 -> 43.3) |
| snap90 | 71.1 | 71.7 | +0.8 % |
| combo3 | 68.6 | 69.8 | +1.7 % |
| translate_lr | 70.7 | 69.0 | -2.4 % |
| lean_in | 72.2 | 71.4 | -1.0 % |

GPU-bound: GPU busy ~13.5 ms a frame, 0.00 ms starved on the still head (B). Only the fast turn, where the stereo
record lands on the critical path, gains. B records all 22-24 chunks once. Stereo check where both captured: L->R
agreement 0.993 / 0.994, mean difference 1.14-1.20 (B) against 0.940-0.991, 1.49-1.71 (A).

## Engine single pass off / on in B (vr_bench ab, ABBA x3, one launch, the user's size, no fps cap)

| trajectory | variant | render-graph CPU p50 / p95 | render path | game thread | GPU frame | interval | fps |
|---|---|---|---|---|---|---|---|
| still | off | 41.54 / 44.97 ms | 14.43 | 13.02 | 14.01 | 14.02 | 71.2 |
| | on | **35.13 / 37.84 ms (-15 %)** | 14.43 | 12.95 | 13.96 | 13.97 | 71.5 |
| yaw_fast | off | 37.29 / 43.17 ms | 15.47 | 13.93 | 14.73 | 15.14 | 65.8 |
| | on | **30.09 / 35.14 ms (-19 %)** | 14.52 | 13.15 | 13.92 | 14.18 | **69.3 (+5 %)** |

HOME-PC (1152x1248 / 768x832, the live switch, one launch): render CPU -17 % / -20 % still and -17 % yaw_fast,
fps +2-3 % still, unchanged on yaw_fast; at the user's 1864x2016 with the fps cap GPU-bound (51-54 fps).

## Steady state at 768x832: A against B (two launches each)

| trajectory | A fps | B fps | B / A |
|---|---|---|---|
| still | 84.1 | 84.5 | +0.4 % |
| yaw_slow | 82.5 | 83.3 | +1.0 % |
| yaw_fast | 66.8 | 68.6 | +2.6 % |
| snap90 | 78.5 | 81.2 | +3.4 % |
| combo3 | 69.8 | 72.0 | +3.0 % |
| translate_lr | 80.3 | 86.0 | +7.0 % |
| lean_in | 76.9 | 78.5 | +2.0 % |

CPU-paced (GPU 26-35 % busy, ~8 ms a frame starved), and paced by the game thread (10.7-13.5 ms), not by the
stereo record: single pass frees the render workers, the world tick sets the frame -- the same as HOME-PC's +3 %.

## Streaming hitches: base against B (hitch_bench, four launches, no fps cap)

The default hop sequence; three of the four short roof hops found no streamed roof here (the windows are turns
without a hop, alike for both builds).

| window | base (2 runs) | B (2 runs) |
|---|---|---|
| first 150 m roof hop | 85.1 / 89.5 fps, max 152 / 177 ms, 37 / 29 hitches | 107.7 / 107.1 fps, max 88 / 91 ms, 7 / 7 hitches |
| teleport home (street) | 50.3 / 50.6 fps, max 206 / 325 ms | 89.2 / 88.8 fps, max 97 / 99 ms |
| City Center roof (870 m) | 24.7 / 30.7 fps, 19 / 20 frames over 100 ms, max 414 / 325 ms | **92.5 / 96.1 fps**, 1 / 1 over 100 ms, max 168 / 167 ms |
| roof -> home (870 m) | 39.3 / 60.2 fps, max 537 / 557 ms | 89.3 / 91.1 fps, max 194 / 189 ms |
| frames over 100 ms, whole sequence | 30 / 30 | 4 / 2 |
| excess frame time of the hitches, whole sequence | 10.6 / 9.3 s | **1.4 / 1.4 s (-85 %)** |

`CyberpunkVR_ArchiveReadPoolCounts`: 8 081 450 buffers handed back, 14 kept. HOME-PC (fps cap on): excess 9.20 /
9.62 -> 0.94 / 0.95 s (-90 %), the City Center window 22.3 / 21.0 -> 66.7 / 66.8 fps. The first base run lost its last
reference window (the simulator did not start the trajectory after a timeout in the window before); its hop windows
are complete.

## Conclusions

- The hitch fixes carry over at full strength: on both machines the long hop goes from ~20-30 fps with half-second
  frames to the scene's normal rate (HOME-PC 67 fps with the cap, this PC 92-96 fps) with one frame over 100 ms;
  -85..-90 % of the excess time.
- Engine single pass takes 5.7-7.2 ms of render-worker CPU a frame off on both machines (-15..-20 %). On the RTX 3060 it
  is headroom only; on the RTX 5070 Ti it shows as frames on fast turns (+5..+7 %) at the user's size, while still
  views stay GPU-bound and the low resolution is paced by the game thread's world tick.
