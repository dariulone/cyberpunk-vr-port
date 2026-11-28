# Engine single pass: the stereo chunk recorded once (2026-11-27)

Continuation of the 2026-11-25 profiling session (head turns lose fps: the GPU waits while the CPU records the stereo
frame; the right eye's record costs ~11.7 ms of render-worker CPU a frame, as much as the left one) and of the D3D-level
single pass (`single_pass.rs`, 2026-09/10: a left draw and its right partner sent as ONE view-instanced draw). The D3D
pass removed the GPU's duplicate geometry work but not the engine's CPU work for the right eye: the engine still prepared
and recorded every right draw so that the port could match it to its left partner. This change stops the engine from
recording the right eye at all.

## What the engine does (IDA, 2.5)

`sub_14033DDA4` is the scene pass driver (render-graph node vtable `0x1430947C0`; the port's detour
`node_features::cvr_nd_pass_driver`). For each chunk of a pass (48-byte entries at pass+48, count pass+60: callback,
flags +8, sort +12, **stage +16**, bucket +20, draw args +24/+28, override +32, shared sort +36, partition +40/+44) it
fetches the stage/bucket's draw list (`sub_14228E460`) and, under engine stereo (feature 98):

```
sub_142093FB0(switch, ctx, 1)      // eye switch: left camera + left half viewport
record(chunk)                      // sub_14229D450 (list -> sub_140334CC0), or sub_140334CC0 for a chunk split over jobs
sub_142093FB0(switch, ctx, 2)      // right camera + right half viewport
record(chunk)                      // the same record again
```

The eye switch is a functor (`sub_142270C40` -> `sub_142270DC0`, or `sub_142270CE0` -> `sub_142271040` for the 2D passes):
the eye's camera clone (`sub_14206EE80`), its constants built and uploaded (`sub_14228C960` -> `sub_14228C9A0` ->
`sub_140334328`, 0x360 bytes) and bound by the binder `sub_140337968(slot 1, resource, stage mask)` into the constant
buffer slot of the context's binding state (`sub_140336D3C`: render context +96; descriptors at +40, layout at +104,
dirty mask +112), then the viewport `sub_140333A44` (x = 0 or the eye's width). Before every draw the draw prep
(`sub_1403359F0`) has the table materializer `sub_140335C3C` copy each dirty table's descriptors into the shader-visible
heap (`ID3D12Device::CopyDescriptors`) and bind it (`SetGraphicsRootDescriptorTable`). So the two records differ in the
camera tables (root parameters 0 and 18 of the material root: b0..b3 of the vertex and pixel stage) and the viewport.

## The change (`engine_single_pass.rs`, `single_pass.rs`)

* **Eye switch** (`sub_142093FB0` detour, inside the driver only): at eye 1 the switch for eye 2 runs FIRST -- the right
  camera's descriptor captured from the binding state after the binder (`single_pass_probes.rs` camera binding detour)
  and its viewport x from the viewport setter (`debug_draw_stereo.rs`) -- then the switch for eye 1. The engine's state is
  the left eye's, as for its own first record.
* **Record** (`debug_draw_stereo::draw_list` = `sub_14229D450`, the geometry packets detour = `sub_140334CC0`): a learned
  stage's chunk is recorded ONCE in broadcast mode; the following eye-2 switch and record are swallowed.
* **Materializer** (`sub_140335C3C` detour, broadcast only): after the engine binds a table that holds the captured left
  camera, the camera slot gets the right camera's descriptor, the table is marked dirty and the ENGINE'S OWN materializer
  runs again -- its allocator, its copy -- making the table the engine would have bound for the right eye. The D3D side
  keeps that handle for the right eye instead of binding it (the list keeps what the engine believes it bound); the left
  descriptor goes back without a dirty bit. A heap change under the second call re-materializes everything on the new
  heap (`sub_1408F864C`) and makes the right tables again.
* **D3D side** (`single_pass.rs` `broadcast_draw`): the engine's state calls are held while broadcasting; each draw is one
  draw of the pipeline's view-instanced twin (twin root: right tables in 0/18, left in 36/37; viewports [left, right])
  or, without a twin, the draw for the left eye and again with the right tables and the viewport moved by the eyes'
  distance. ExecuteIndirect is sent for both eyes the same way. At the record's end the list gets the engine's state back.
* **Only stages whose eyes' records match** (`engine_single_pass_rules.rs`): a stage is first recorded twice and the D3D
  pairing compares every right draw with its left one (pipeline, arguments, root/tables/topology, vertex/index buffers,
  stencil, blend, viewport, scissor; not the shading rate) and the draw counts; 60 clean frames (`CyberpunkVR_Engine
  SinglePassLearnFrames`) make it broadcast. A difference bans the stage for 1800 frames (`...BanFrames`; the reason in
  `CyberpunkVR_EngineSinglePassStageWhy`); a dispatch or clear inside a broadcast record, or a draw without a right
  camera, bans it too. Every 900 frames (`...Revalidate`) one frame records everything twice and checks again.
  Live switch `CyberpunkVR_EngineSinglePass` (1 default); counters `CyberpunkVR_EngineSinglePassCounts`, per-stage
  state `...Stages`; a log line every 1800 frames.

## The frame profiler (`frame_profiler.rs`, `tools/vr_bench`)

One record per game Present: frame interval, the render graph's CPU (every top-level node's time summed over the render
workers), the render path (first node -> Present), the game thread's frame, the GPU frame (first list -> last), the
chunks recorded once and twice. `vr_bench run` prints it per trajectory, `vr_bench ab` per variant; the GPU's busy time
(gaps excluded) stays the GPU queue timeline's (`--timeline-on`).

## Measurements

Ryzen 7 5700X + RTX 3060, OpenXR simulator (Quest 3 profile), AutoSave-4 (street), 1152x1248 per eye (launcher
custom_res, so the GPU is not the only limit), `xr_fps_cap=0`, frame generation off; `vr_bench ab` with the live switch,
ABBA in one launch, still head, stereo check per window.

First run (build A807AD0A): the right eye lost most of its geometry (L->R geometric agreement 0.706, mean difference
38-45 against 0.934 / 3.1 with the switch off). The dynamic camera constant buffer has ONE CPU descriptor per resource
and render context, repointed at every upload (`sub_140334374` -> `sub_1403345BC`): after the left eye's switch the
captured "right" descriptor showed the left camera's data. Fixed by copying the right eye's CBV into the port's own CPU
descriptor right after its switch (`CopyDescriptorsSimple`, a non-shader-visible heap of the port's, 8 per thread).

| run | variant | render CPU p50 (summed over workers) | render path p50 | game thread p50 | GPU frame p50 | interval p50 | chunks once / twice | stereo L->R agreement / mean diff |
|---|---|---|---|---|---|---|---|---|
| esp-still2 (8C1F57AE) | off | 36.83 ms | 11.02 | 9.04 | 10.47 | 10.51 | 0 / 0 | 0.934 / 2.78 |
| | on | 35.15 ms | 10.99 | 9.05 | 10.56 | 10.57 | 9 / 13 | 0.935 / 2.79 |
| esp-still3 (48B05BD7) | off | 37.05 ms | 10.87 | 8.92 | 10.40 | 10.36 | 0 / 0 | 0.935 / 2.74, 0.934 / 2.77 |
| | on | 35.18 ms | 10.87 | 8.93 | 10.42 | 10.40 | 9 / 13 | 0.935 / 2.63, 0.934 / 2.61 |

The eyes agree as well as with the engine's two records; the render graph's CPU falls by ~1.8 ms a frame (5 %) with 9
of 22 chunks a frame recorded once.

**The bans were draw ORDER, not content.** Logging the differing buffers (`same_range`: the bytes each draw reads, through
the upload registry) showed two pairs only -- static vertex buffers of other sizes at the same draw position: the
engine sorts these stages per eye camera, so the n-th draws of the two records can be two objects. Learning now compares
the records as MULTISETS of draw signatures (`single_pass.rs signature`: engine and bound pipeline, arguments without
the start instance, topology, root, index buffer, the vertex buffers the pipeline reads except per-instance slots,
stencil, blend, viewport size): every right draw must take one of the left record's. The broadcast then draws the left
eye's order for both eyes (opaque order only changes overdraw; for transparent the left eye's sort).

| run | variant | render CPU p50 / p95 | render path | game thread | GPU frame | interval | fps | chunks once / twice | stereo L->R |
|---|---|---|---|---|---|---|---|---|---|
| esp-set (6C958038) | off | 37.32 / 40.84 ms | 11.11 | 9.09 | 10.57 | 10.59 | 93.1 | 0 / 0 | 0.934 / 2.76, 0.934 / 2.72 |
| | on | **31.02 / 33.74 ms** | 10.80 | 8.87 | 10.38 | 10.36 | 95.2 | **22 / 0** | 0.935 / 2.69, 0.935 / 2.76 |

Every stage is recorded once (depth_prepass, gbuffer_*, post_gbuffer, hair_*, velocitybuffer, unlit, hologram_depth,
transparent_depth_write, transparent), no ban, no hazard: -6.3 ms of render-worker CPU a frame (-17 %), p95 -7.1 ms.

### Less GPU: 768x832 per eye, without the stereo capture in the windows (ABBA x3)

The stereo capture inside an `ab --stereo` window costs frames; these A/Bs run without it (the eyes were checked
above and in the runs below).

| trajectory | variant | render CPU p50 / p95 | render path | game thread | GPU frame | interval | fps (window range) |
|---|---|---|---|---|---|---|---|
| still | off | 33.42 / 39.10 ms | 10.20 | 8.29 | 9.88 | 9.81 | 99.5 |
| | on | **26.70 / 30.99 ms** | 9.85 | 8.05 | 9.62 | 9.51 | **102.7** |
| yaw_fast | off | 33.01 / 36.68 ms | 10.31 | 8.53 | 10.00 | 9.97 | 98.7 |
| | on | **27.28 / 31.67 ms** | 10.34 | 8.60 | 10.09 | 10.02 | 97.1 (ranges overlap) |

Render CPU -20 % (still) / -17 % (yaw), p95 -21 % / -14 %; fps +3 % still, unchanged on the fast yaw. With the switch on
(`run`, 768x832): GPU busy 6.8 ms a frame, idle 2.5 ms of which 2.2-2.5 ms "starved" (the CPU late): the frame is CPU-paced.

**What paces the frame now** (node + chain timeline, `CVR_CHAIN_TIMELINE=1`, `vr_bench run --node-timeline still`,
`tools/hitch_tests/node_timeline.py --analyze`, switch on, 212 frames, interval 9.23 ms): the game thread's frame is
7.85 ms, of which the world tick is 7.68 ms -- the whole of it the game thread waiting on the world tick's jobs (its
counter wait), which run on the same 16 workers as the render graph. The render graph of a frame starts only after the
game thread's frame submit (+3.1 ms from the Present; MAIN idles 2.9 ms between EndFrame C28A18 and SceneDrv 332D5C),
peaks at ~10 nodes in flight at +6.5 ms and ends by +10.5 ms. So the cycle is the game thread's: world simulation
(animation, physics, AI, streaming jobs), not the stereo record -- engine single pass took the second record off the
workers; the next CPU limit is the world tick.

### The user's settings (1864x2016 per eye, fps cap on)

`vr_bench run` still / yaw_fast / snap90, switch on: 51.0 / 52.2 / 53.7 fps, GPU busy 19.0 / - / 18.3 ms with 0.00 ms
starved: GPU-bound as before (the 2026-11-24 Rust bench: 51.6 fps still); all 22 chunks once; stereo check L->R
0.937 / 0.938, mean difference 2.30 / 2.01 -- the same agreement as the engine's two records. On this RTX 3060 the
change is CPU headroom (render workers -6..-7 ms a frame) rather than fps; a faster GPU, lower resolution or frame
generation turn it into frames where the frame was CPU-paced. The frame stays GPU-bound here (GPU frame = interval), so fps does not move.
Recorded once: depth_prepass, gbuffer_velbuff_discarded, gbuffer_discarded, post_gbuffer, hair_alpha_accum,
hair_basecolor_blend, velocitybuffer, hologram_depth, transparent_depth_write. Recorded twice (banned: right draws with
other index/vertex buffers, reason bit 3): gbuffer_velbuff_regular, gbuffer_regular, unlit, transparent -- gbuffer_regular
is the most expensive stage, so most of the right eye's ~11 ms is still recorded.
