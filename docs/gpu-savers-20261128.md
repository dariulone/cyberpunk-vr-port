# The GPU savers under engine stereo: foveated DLSS, foveated VRS, the hidden-area mask, CAS (2026-11-28)

Ryzen 7 5700X + RTX 3060, OpenXR simulator (Quest 3 profile), AutoSave-4 (street, night, rain), the user's settings:
1864x2016 per eye, fps cap on, DLSS Balanced with the Transformer model (DLSS sharpness 0.15), engine stereo + engine
single pass, ray tracing / SSR / AO off. The frame is GPU-bound (GPU frame = interval).

## The bench (`tools/vr_bench/gpu_features.py`, `image_quality.cpp`)

One owned launch; the port reads `config/vrport.ini` by its write time, so each variant is a set of ini values written
over the run's copy of the file (the file is put back byte for byte at the end). Per variant: an 8 s still window of
the frame profiler (fps, GPU frame), the GPU time of every render-graph node, the savers' own reports
(`CyberpunkVR_FoveatedReport`, `CyberpunkVR_FixedVrsReport`, `CyberpunkVR_HiddenAreaMasked/SkyResets/NearResets`,
`CyberpunkVR_RateFoveationCounts`), and a capture of both eyes (the framegen capture: colour at the output size).
Right after each variant a reference capture with the savers off is taken (`--no-paired` turns it off): the scene's
light, rain and exposure drift over a run, so comparing with the run's first frame mixes the saver's effect with the
drift (off against off was 30 dB apart after two minutes). `image_quality.exe A B OUT [--region w,h,ox,oy]` compares two
captures on luma: PSNR and the sharpness ratio (B's Laplacian energy over A's) over the image, a 6x6 grid and -- for a
foveated region -- its centre, the band round its edge and the periphery; writes a difference map, B's picture and 1:1
crops across the region's edges. `--diag` first records the engine's shading-rate state per node (the VRS census) and
the native depth clears and scene-depth barriers.

## Where the GPU frame goes (19.1 ms, savers off)

| node | ms | |
|---|---|---|
| RenderElements (G-buffer, both eyes, view-instanced) | 3.60 | |
| DLSS evaluate, eye 0 + eye 1 | 2.44 + 2.50 | Transformer at 1081x1169 -> 1864x2016 per eye |
| RenderLightBuffers (tiled lighting, compute) | 2.11 | |
| RenderLightsIntegrate (per eye) | 0.82 + 0.81 | |
| DecoupledParticleLighting, ComputeWaterImpulse, ComputeWaterFFT (async compute) | 0.53, 0.52, 0.12 | overlap the graphics queue |
| VolumetricFog | 0.43 | |
| ApplyBloomAndTonemapping | 0.41 | |
| Present (the back buffer the eye snapshot is taken from) | 0.38 | |
| ScreenSpaceRain | 0.34 | rain |
| GlobalIllumination | 0.33 | |
| ApplyDLSS (outside the evaluates) | 0.31 | |
| RenderShadowmask | 0.28 | |
| ApplyContrastAdaptiveSharpening (the game's own, DLSS sharpness) | 0.24 | |
| DrawHUD, CompositionPostProcess, RenderFinal2D, ComputeShadingRateImage | 0.22, 0.20, 0.19, 0.18 | |
| the port's per-eye DLSS copies (right eye's inputs, its output) | 0.15 + 0.08 | |

DLSS is the largest single item (4.9 ms, a quarter of the frame); the G-buffer and lighting about as much again. No
pass runs per eye that could run once: what is left per eye is per pixel.

## What was broken, and the fixes

### Foveated DLSS (`foveated.rs`, `foveated_dlss.rs`, `cvr-gpu foveated_gpu.rs`)

It ran under engine stereo (per-eye DLSS), 52.5 -> 56.2 fps, but the centre -- meant to be the game's own DLSS -- was
visibly softer than native: sharpness 0.64 of the reference taken right after (the noise floor of two captures of the
same mode is ~0.92). The centre's DLSS output was bilinearly resampled into the eye image at a fractional offset (the
crop's origin x 1864/1081 is not a whole output pixel): a half-pixel shift is a two-tap box blur. The periphery's DLAA
output (0.435 of the eye's size in Balanced) was stretched bilinearly 2.3x (sharpness 0.27). And the region sat on the
image centre, while on an asymmetric headset the eye looks straight ahead through a point ~12 % of the width towards
the nose (Quest 3: 62 % across, 41 % down).

* The crop is placed so its origin and size land on whole output pixels (a search of a few render pixels around the
  wanted ones, within 0.05 px), and Composite reads the centre's output by the pixel (`Load`), never resampled; the
  periphery is sampled only outside it.
* The periphery is upscaled by Catmull-Rom (nine bilinear taps) clamped to its four nearest texels (no ringing).
* The region is centred on each eye's lens axis (`foveated::eye_axis`, from the eye's asymmetric window), the offsets
  are from there: new keys `xr_foveated_center_x/y`; the old image-centred `xr_foveated_offset_x/y` are migrated
  relative to their old default (y -10 % was a hand-placed axis).

Centre sharpness 0.64 -> 0.87, periphery 0.27 -> 0.57 (Balanced); the composite costs ~0.2 ms more (the Catmull-Rom
taps on the periphery's pixels).

### VRS (`rate_foveation.rs`, `fixed_vrs.rs`)

Under engine stereo it was switched off ("one eye per target"), so `xr_vrs` did nothing. A census of the engine's
shading-rate state per draw (`CyberpunkVR_FixedVrsCensus`) showed what to build on: the engine computes its own adaptive
FidelityFX rate image every frame -- 136x74 tiles of 16 px over the side-by-side 2162x1169 target of both eyes -- and
binds it with the OVERRIDE combiner for ~285 000 G-buffer draws a second (and RenderBackground). The old fixed VRS
replaced that image on its draws with a fixed map whose centre is all full rate, losing the engine's own coarse tiles
there; it gained 2-3 % in its day.

Now the engine's image itself is made coarser, in place, after the engine wrote it: 2x2 outside each eye's centre
(`xr_vrs` 1), also 4x4 beyond a ring 8 % further out (2), the coarsest rate on the hidden-area mask's tiles, each axis
the coarser of the engine's rate and the foveation's (never 1x4/4x1). The engine keeps binding it exactly as before,
so every draw it shades at a variable rate takes the foveation and nothing else does. The compute pass is recorded at
the END of the command list that writes the image (just before its Close: nothing of the engine's follows there, so its
cached pipeline, root signature and heaps need no restoring), the list being found by the image's own barriers: a
barrier log (`CyberpunkVR_RateFoveationProbe` 3) showed ComputeShadingRateImage (0x55831C) only READS the image
(SHADING_RATE_SOURCE -> NON_PIXEL_SHADER_RESOURCE), PrepareShadingRateImage (0x557C28) writes it (-> UNORDERED_ACCESS)
and Synchronize (0x655FAC) hands it to the draws. A first build keyed on ComputeShadingRateImage's dispatch foveated
the image before the engine overwrote it: the readback probe (`CyberpunkVR_RateFoveationProbe` 1: the image before and
after the pass, as a histogram in the log) showed the pass working and the picture showed no change.

The engine's image in this scene is 97 % full rate (its adaptive rate barely coarsens a dark street); after the pass
with the defaults (70 % x 65 %, mode 2) 45 % of the tiles are full rate, 20 % 2x2, 34 % 4x4. A 20 % centre with 4x4
around it (a test, not a setting) gives 55.0 fps and a visibly coarser periphery -- proof the rates reach the draws.

### The hidden-area mask (`hidden_area.rs`, `hidden_area_runtime.rs`, `cvr-xr visibility_mask.rs`)

Under engine stereo it did nothing: its depth clears were refused for "both eyes in one target", and the scene depth
(2162x1169, two eyes wide) failed its aspect check. Now each eye's cells are cleared in its half of the target with its
own frustum (the near plane while the G-buffer draws, the far plane before the readers), and the VRS pass gives the
hidden tiles the coarsest rate.

Its shape: the user-sized ellipse (`xr_hidden_area_radius`) is a guess -- 100 % (touching the panel's edges) hides 18 %
of a Pico 4's pixels and may hide what a Quest 3 shows, 115 % (the default) only the far corners. The runtime knows the
lens: `XR_KHR_visibility_mask` is now enabled when offered, each eye's line loop asked for at the first located views
and again on `XrEventDataVisibilityMaskChangedKHR`, and kept only when it is plausible for the eye's FOV (it holds the
straight-ahead direction and stays within the FOV's tangents: a runtime answering in other units leaves the ellipse in
place). `xr_hidden_area=1` uses that outline when the runtime gives one (else the ellipse), `2` the ellipse only; the
overlay shows which and the outline's points. The VRS pass takes the smallest quadrant ellipse holding the outline
(everything outside it is hidden for certain). Tested with the OpenXR simulator given the extension
(`tools/vr_bench/simulator/runtime-visibility-mask.patch`: an ellipse at 108 % of each eye's FOV clipped by its
rectangle): 64 points per eye taken, each eye's mask centred on its own lens axis.

### CAS (`cvr-gpu sharpen_pass.rs`)

The filtered colour was extrapolated four times past AMD's filter (`lerp(e, sharp, 4 * amount)`): at 0.5 the image's
Laplacian energy was x2.8, halos where CAS is built to avoid them. Now the amount is CAS as AMD defines it: up to 0.5 it
fades the filter in at its lowest sharpness, above 0.5 it raises CAS's own sharpness to 1 (`xr_sharpness`, the emphasis,
is a floor for it); the filtered colour is never extrapolated. On engine stereo's side-by-side snapshot the 3x3 taps
stay inside the pixel's own eye (they read the other eye across the seam). It still costs ~0.3-0.6 ms at this size: a
copy of both eyes into a scratch and a full-screen pass over them.

Both the HLSL (the default) and the Rust shaders (`rust/shaders/passes`: `foveated.rs`, `fullscreen.rs`, the new
`rate_foveation.rs`) were changed; `cargo xtask shaders` rebuilt the three DXIL files (the others it rebuilt differently
without a source change were put back).

## Measurements

Final build, one launch (`gpu_features.py --label final`, build/vr-bench/20261128-152309-gpu-final), each variant
against a reference taken right after it (sharpness: the variant's Laplacian energy over the reference's; the reference
of two captures of the same mode is ~0.90-0.92):

| variant | fps | GPU frame | per node (ms) | picture |
|---|---|---|---|---|
| off | 52.5 (51.8 at the end) | 19.03 | DLSS 5.45 incl. ApplyDLSS and the port's copies, G-buffer 3.43 | |
| foveated DLSS Balanced (`xr_foveated_dlss=2`) | 55.8 | 17.94 | DLSS 4.26 | centre 0.87, periphery 0.58 |
| foveated DLSS Performance (3) | 56.7 | 17.64 | DLSS 4.21 | centre 0.88, periphery 0.55 |
| VRS 2x2 + 4x4 (`xr_vrs=2`) | 53.7 | 18.61 | G-buffer 3.11 | 0.98-0.99 everywhere |
| hidden area, the runtime's lens outline (`xr_hidden_area=1`, the simulator's 108 % ellipse) | 52.9 | 18.92 | lighting -0.35 | outside the lens only |
| all three, Balanced | 57.8 | 17.29 | G-buffer 2.76, DLSS 4.70 | centre 0.95 |
| all three, Performance | 58.4 | 17.08 | | centre 0.96 |
| CAS 0.5 (`xr_sharpmix=0.5`) | 50.7 | 19.69 | Present 0.36 -> 0.75 | sharpness x1.86 (x2.8 before) |

All three savers together: +10-11 % fps, -1.7 to -2.0 ms of GPU a frame. A check of the build with the descriptor
ring (ringcheck): off 52.3, all three 58.0.

Earlier run of the same build before the VRS writer fix (fix1, VRS ineffective then): off 52.4, foveated Balanced
55.7, Performance 56.4, hidden area at 100 % (ellipse) 53.7 (RenderLightBuffers -0.31, RenderLightsIntegrate -0.29 ms:
the hidden pixels read as sky), CAS 0.5 / 1.0 50.8 / 50.8. VRS after the fix (vrsdiag4): off 52.4, mode 1 53.3, mode 2
53.6. The simulator's lens outline (lens1): off 52.2, outline 53.1, the 100 % ellipse (hides more) 54.0.

## What else eats the GPU, and what could be done

* DLSS: 4.9 ms. The Transformer model costs about twice the CNN one (preset E); the game's DLSS model setting is the
  largest lever (~-2.5 ms). Foveated DLSS keeps the game's model in the centre and runs the periphery as DLAA with the
  CNN preset at reduced resolution. The port's per-eye split copies the right eye's inputs and output (0.15 + 0.08 ms):
  DLSS writes nothing at an output offset (engine_stereo_dlss.rs).
* G-buffer 3.6 ms: geometry as much as shading -- 4x4 over 85 % of the screen saves 0.9 ms of it.
* Lighting 3.7 ms (tiled buffers + per-eye integration): the hidden-area mask removes what lies outside the lens (sky
  is skipped there).
* Water (impulse + FFT 0.64 ms), particle lighting (0.53 ms) run on the async queue; rain 0.34 ms, fog 0.43 ms, GI
  0.33 ms are the scene's.
* The game's own CAS (0.24 ms, its DLSS sharpness 0.15) runs in addition to the port's when both are on.
* The port's own: the eye snapshot in Present 0.38 ms, the HUD 0.22 ms, CAS 0.3-0.6 ms when on, foveated DLSS's
  prepare and composite ~0.4 ms when on.

## Diagnostics kept

`CyberpunkVR_FixedVrsCensus` (1 count, 2 log: the engine's rate state per node), `CyberpunkVR_RateFoveation` (live
switch), `CyberpunkVR_RateFoveationCounts` (passes, frames left alone, failures, images, draws recorded after the write
on the writing list), `CyberpunkVR_RateFoveationProbe` (1: the image before and after the pass, 3: every transition of
the image with its node).
