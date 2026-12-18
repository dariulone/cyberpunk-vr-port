# Foveated RT local shadows (`xr_shadow_checker`)

**In one line:** outside a circle around the gaze, the ray-traced shadows of local lights (lamps, neon, headlights)
trace 1 pixel in 4 instead of every pixel; the shadow filter that already runs on every pixel rebuilds the other 3.

Developed and measured by Claude (Anthropic's AI model, in Claude Code); headset-tested by a player.

Off by default. `vrport.ini`, applied live: `xr_shadow_checker=393516` (gaze-centred, radius 0.3, 1 in 4).

## Why

`RenderRayTracedLocalShadow` traces every pixel of both eyes at full resolution (2197 × 2175 per eye at the default
resolution, one `DispatchRays` per eye), for every shadow-casting local light. The port already foveates the AO and
reflection RayGens and the local-shadow *filters* through cb6[207], but leaves every shadow RayGen alone. The note in
`foveated_rt_trace_shaders.py` explains why: skipping sun-shadow traces returns unoccluded light and cuts sunlit
rings into shaded areas.

This patch does skip local-light traces, but no skipped pixel is left without a value. It marks each skipped pixel,
and the existing pass-1 filter (3×3, depth-weighted) treats a marked pixel as missing and fills it from its traced
neighbours. In night scenes full of lamps the local-shadow rays are one of the larger RT costs, and periphery detail
there is already reduced by foveated DLSS / RR.

## What it changes

| File | Change |
|---|---|
| `tools/asym_tests/shadow_checker_shaders.py` (new) | builds both twins; also composed into `foveated_rt_trace_shaders.py` |
| `src/Shaders/stereo_rt/9487cc6fab9a6e76.dxil` (new) | `rgs_shadow_main`, local lights: skip + marker |
| `src/Shaders/stereo_rt/3ed0bd4a1957e0cc.dxil` | pass 1 = the port's foveated pass 1 + marker handling |
| `block_rewrites.rs` | `CyberpunkVR_ShadowCheckerRadius` → cb6[207].w (the reserved word) |
| `foveated_lighting.rs` | ini key `xr_shadow_checker` |

The other five stereo_rt twins rebuild byte-identical to the ones in the repo.

### RayGen `9487cc6fab9a6e76`
- `d² = 2·((x/w − cu)² + (y/h − cv)²)`. The centre is the gaze from cb6[207].x when bit 18 is set and a gaze was
  sent, otherwise (0.5, 0.5).
- A pixel is skipped when `d² > radius²` and it is not even-x even-y (bit 17), or not on the checkerboard (no bit 17).
- Skipped pixels take neither the screen-space march (the `%183` branch) nor the `TraceRay`. They store `2e4` in the
  light's `localShadowImage` slot; real values are 0 (light doesn't reach), the blocker distance, or 1e4 (miss).
- Lights without a filter slot (slot 255) are never skipped. The lighting pass shadows them straight from the
  bitmask, with no rebuild.
- The skipped pixel's bitmask bit says "lit". It is only read for slot-255 lights, which are never skipped.
- Only active with the port's "FRT" tag in cb6[207].z and a non-zero radius. Otherwise every pixel traces as before.

### Pass 1 `3ed0bd4a1957e0cc` (on top of `patch_local_shadow_pass1`)
- Neighbours holding a marker (> 1.5e4) get zero weight, as 0 already did.
- A marker centre starts with zero weight and always runs the 3×3, including inside the port's skipped periphery
  blocks.
- If every neighbour is rejected (total weight 0), the result is "lit" (1.0) instead of a division by zero.

### Bits of `xr_shadow_checker`
| Bits | Meaning |
|---|---|
| 0..15 | radius in thousandths of the eye's half-diagonal (0 = off) |
| 17 | 1 in 4 (even-x even-y traced); without it 1 in 2 |
| 18 | centre on the gaze instead of the eye's middle |
| 20 | debug: skipped pixels store 0, so the skip pattern shows dark |

Useful values: `393516` (gaze, r 0.3, 1 in 4), `262544` (gaze, r 0.4, 1 in 2), `131372` / `400` (same, eye-centred).

## Measured

RTX 5090, Bigscreen Beyond 2e, port 0.3.0, game 2.51, DLSS Quality + RR on, the port's foveated DLSS/RR and
foveated lighting on. Live A/B in one launch (ABBA, 3 cycles), GPU time per frame from the scene GPU profiler.

| Scene | Value | Local-shadow rays | Whole GPU frame |
|---|---|---|---|
| Night alley, many lamps | `393516` (gaze, 1 in 4) | −1.7 ms | **−1.6 ms (≈ 8 %)** |
| Night alley | `131372` (centre, 1 in 4) | −1.6 ms | −1.4 to −1.7 ms |
| Night alley | `400` (centre, 1 in 2) | −1.0 ms | −0.8 to −1.2 ms |
| Daylight / few local lights | `393516` | — | ~0 to −0.4 ms |
| Night alley, this branch's build, foveated DLSS 4 | `393516` | −1.5 ms | −1.9 ms (18.2 → 16.3 ms) |
| Night alley, this branch's build, **frame generation off** (`xr_framegen=0`) | `393516` | −1.7 ms | −1.6 ms (18.2 → 16.6 ms, 51.8 → 56.8 fps) |

With RR off, `131372` saves −2.4 ms in the same alley.

With frame generation off, the filter pass costs +0.17 ms (it now runs its 3×3 on the skipped pixels) against −1.7 ms of rays.

`cargo test`: cvr-render 664 passed (including a new `xr_shadow_checker` round trip). Two cvr-gpu tests
(`world_marker_vertex_shaders_alike`, `a_midpoint_depth_moves_along_the_motion_vectors_on_warp`) fail on this machine
with or without this change; cvr-gpu depends on none of the changed crates.

## Image

- **RR off:** the rebuilt periphery is within +0.7 sRGB levels of stock.
- **RR on:** screenshots show the rebuilt periphery ~1 % brighter, up to +3 sRGB levels in one eye in one scene.
  The cause is Ray Reconstruction reacting to the rebuilt input:
  - Skipping vs. tracing-and-discarding gives the same bias.
  - Pass 2 and the bitmask are not involved.
  - Copying one real neighbour instead of averaging only reduced it slightly.
- **In the headset:** in a blind A/B/A (off / on / off, tester not told the order) the tester could not tell them
  apart, and reported no shimmer or artefacts in free play.

## Profiler fix (separate commit)

`DispatchRays` had no profiler range, so ray time was billed to whatever range was open before it.
`MarkTransparentShadow` showed 3.4 ms for 64 triangles and 112 pixels. The fix gives each `DispatchRays` its own
range (detail flag `0x400000`).
