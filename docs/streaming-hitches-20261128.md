# Streaming hitches: what froze the frames after a teleport, and two fixes (2026-11-28)

Ryzen 7 5700X (16 threads) + RTX 3060, OpenXR simulator (Quest 3 profile), AutoSave-4, the user's settings
(1864x2016 per eye, fps cap on, DLSS Balanced, engine stereo + engine single pass).

## The bench (`tools/vr_bench/hitch_bench.py`)

One owned launch; a sequence of windows, each a hop through the port's development commands (`dev_cmd.rs`, the marker
`cvr_dev_commands` beside the exe for the run) -- `roof:x,y` (the highest flat roof within 20 m of a point; its
collision must be streamed: 150 m from the player works, 250 m does not), `open` (the open City Center roof, 870 m
from the save's street), `home`, `none` -- then 1 s still, the simulator's `yaw_fast` (6 s, 283 deg/s) and 1.5 s
still. Every frame of the frame profiler is kept with its Present QPC. `--etw` records the sequence with wpr (CPU
sampling and context switches with stacks, disk and file I/O, hard faults) and keeps the run's DLL + PDB in
`symbols/`. The port shows its loading screen at every hop that moves the player far or high (`load` column): the game
streams the destination; frames keep coming.

## The analysis (`etw_hitch.exe`, `hitch_etw.py`)

tracerpt leaves the context switches undecoded on this Windows (Thread v5 CSwitch, "DataSize=28") and takes minutes
on a 4 GB trace, so `etw_hitch.cpp` (built by `build_etw_dump.bat`) reads the trace itself in one pass on its raw
clock -- QPC, the frame profiler's clock -- with the frames as intervals: the CPU of every game thread and of every
other process per frame (exact, from the switches), the game thread's waits (reason, the thread that readied it, the
stacks it waited on and was readied from), CPU samples with stacks (kernel and the deferred user part joined), the
game's disk reads, file reads by file and hard faults. `hitch_etw.py` names the frames (game functions from the IDA
table of 2.5, the port's from the run's PDB, system DLLs by exports, kernel functions from Microsoft's symbol server)
and compares the hitch frames (over twice the window's median and 12 ms over it) with the normal ones. `etw_dump.cpp`
dumps the same events as text for a look by hand.

## What the hitch frames were (explore2: 193 hitches, 87 ms on average)

* All 16 hardware threads busy (15.4 on average, 9.6 in normal frames); the engine's job workers (`redDispatcher#`)
  984 ms of CPU per hitch frame against 115.
* **44 % of the game's CPU in hitch frames was one memset** (96 of 216 s of samples): `sub_1407B2368` zeroing a fresh
  1 MB scratch buffer for every job of the archive source (`serializationAsyncSourceImpl`, `sub_1407B1EA8`). The
  source's pool holds two buffers (`sub_1407B1CBC`); up to ~16 jobs run at once (the limit is the worker count less a
  reserve, `sub_14201EB10`); a job that finds the pool empty allocates one, zeroes it, uses it and frees it -- only a
  buffer that came from the pool goes back (the job's guard `sub_14201E930` pushes it when the job's flag says so).
  User mode only (no page faults): memory bandwidth. In normal frames the same memset was ~12 % of the workers' CPU.
* **The game thread spent ~21 ms per hitch frame in `NtQueryVirtualMemory`** (`MiGetPageProtection`): the port's
  `VRIK_DoArmPlayer` asked VirtualQuery about the player's animated object, its two owners and its reference pose
  before reading them. On the game's heap a VirtualQuery walks the page tables of the whole committed region (7-13 ms a
  call), and the resolve runs every frame while the rig is not armed -- which it is not right after a teleport (the
  pose hook stops matching, `anim_inputs.rs` re-arms after 10 stale frames and then every frame until it succeeds).
* The game thread waiting for a core: `WrYieldExecution` 17 ms per hitch frame -- its job wait pumps messages
  (`sub_14026D9A0` -> PeekMessageW), PeekMessage yields, and with every core busy the yield costs a quantum.
* Pipeline compiles: frames where four or five workers spend 100-300 ms in the driver's compiler (`nvgpucomp64`)
  under CreatePipelineState for materials streamed in, the game thread waiting on their counter; the port's twin
  compiler threads (below normal priority) compile at the same time.

## The fixes

1. `archive_read_pool.rs`: a detour of the guard `sub_14201E930` (its code checked against 2.5's bytes before it is
   installed) sets the job's flag for every buffer it hands back, so a buffer made because the pool was empty stays in
   the pool. The pool grows to the most jobs that ran at once and the allocations and memsets stop. The pool's own
   buffers were never zeroed again on reuse, so nothing relies on zeroes. `CyberpunkVR_ArchiveReadPoolKeep` (1, live),
   `CyberpunkVR_ArchiveReadPoolCounts` [buffers handed back, of them kept]: one session 5 718 634 / 14 -- fourteen
   buffers (14 MB) kept, every other job reused one.
2. `vrik_arming.rs` (`arm_player_locked`), `pose_rig.rs` (`VRWeaponRigArm`), `provider.rs` (`prov_stub`): the engine's
   objects are read under SEH (`cvr_engine::code::read`, whose first-chance handler stands before the engine's
   crash reporter) instead of being checked with VirtualQuery first; the reference pose is copied under SEH and the
   policy reads the copy.

## Measurements

`hitch_bench` without ETW (the trace's stack walks load the workers), the default sequence (four 150-200 m roof hops,
home, the 870 m roof, home), A/B in four launches with the DLL swapped (base = the same tree without the two fixes,
1D3B60CF; fix = 572044D2):

| window | base (2 runs) | fix (2 runs) |
|---|---|---|
| first 150 m hop | 62.3 / 60.8 fps, 26 / 30 hitches, max 170 / 210 ms | 72.1 / 70.8 fps, 2 / 3 hitches, max 71 / 74 ms |
| roof -> home (street) | 42.0 / 41.2 fps, max 311 / 255 ms | 61.8 / 62.0 fps, max 91 / 87 ms |
| home -> City Center roof (870 m) | 22.3 / 21.0 fps, 15 / 16 frames over 100 ms, max 484 / 512 ms | 66.7 / 66.8 fps, 1 / 1 over 100 ms, max 155 / 151 ms |
| roof -> home (870 m) | 47.0 / 39.0 fps, max 461 / 678 ms | 61.3 / 62.7 fps, max 169 / 160 ms |
| excess frame time of the hitches, whole sequence | 9.20 / 9.62 s | **0.94 / 0.95 s (-90 %)** |

The VirtualQuery fix alone (an earlier sequence, one run each): frames over 100 ms 39 -> 18, excess 11.4 -> 8.6 s;
the pool takes most of the rest. Windows without a hop are unchanged (52 fps, GPU-bound). A trajectory timeout of the
simulator (its trajectory runs on the XR thread's display clock) happened once with each build; the bench keeps such a
window and puts the head back.

Steady state is unchanged (a streamed scene has no archive jobs to speak of): `vr_bench run` at 768x832 without the
fps cap, base / fix twice in alternation, still 107.0 / 111.0 vs 108.6 / 108.4 fps, yaw_fast 103.2 / 104.5 vs 105.3 /
102.1, snap90 106.3 / 107.1 vs 105.3 / 105.4; render-graph CPU 26.0-27.2 ms and game thread 7.5-8.2 ms in all four.

## What is left in the hitch frames (fix-etw: 25 hitches, 65 ms on average)

* The worst frames (150-175 ms): the game thread spins in its job wait (`sub_14026D9A0` under the world tick's counter
  wait `sub_14069C788` -> `sub_1405D3CFC`) while the workers decompress what the archive jobs read -- 73-80 MB of
  disk reads in such a frame, ~450 MB/s, which is what this machine's C: (a DRAM-less NVMe, Patriot P300) delivers
  for these reads; only 8.5 of 16 cores busy. The reads are unbuffered (they reach the disk again on every visit).
* First-time pipeline compiles of streamed materials: the engine's own CreatePipelineState on its workers (the driver's
  compiler, `nvgpucomp64`) with the game thread waiting on their counter. The port's view-instanced twins are built on
  its own below-normal threads and its shader-patch twins at their first bind (15 known shaders, once each); neither is
  on the engine's critical path.
* Normal frames now: 7.4 cores busy (9.6 before), the workers 89 ms of CPU a frame (115 before).

## Where the frame's time goes otherwise (what else could be cut)

* At the user's settings the frame is GPU-bound (~19-20 ms): `vr_bench run` GPU per node -- DLSS 2.48 + 2.45 ms (the
  Transformer preset, one evaluate per eye at 1864x2016), RenderElements 3.54 ms (both eyes, view-instanced),
  RenderLightBuffers 2.02, RenderLightsIntegrate 0.78 + 0.84, the rest under 0.7 ms each; ComputeWaterImpulse and
  DecoupledParticleLighting run on the async queue. No eye-independent pass runs twice: what is left per eye is per
  pixel. The GPU levers are the user's own choices -- DLSS preset (CNN evaluates in about half the Transformer's time),
  the port's fixed foveated DLSS (`xr_foveated_dlss`) and VRS (`xr_vrs`), the hidden-area mask (`xr_hidden_area`,
  ~0.4 ms on a city roof at 100 %).
* The port's own CPU on the render workers in normal frames (ETW, port code as the innermost frame): ~4.5 ms a frame
  plus ~1.8 ms of system calls it makes, of 89 ms -- spread over the D3D12 hooks (the heaviest, the single-pass draw,
  0.2 ms); the rest under the hooks is the engine's own D3D12 work in the runtime and the driver.
* CPU-paced (low resolution): the game thread's world tick (it waits on the world's jobs on the same 16 workers),
  see `docs/engine-single-pass-20261127.md`.
