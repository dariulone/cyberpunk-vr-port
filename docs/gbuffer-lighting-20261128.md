# G-buffer and lighting under engine stereo: what they cost, why, and what was changed (2026-11-28)

Ryzen 7 5700X + RTX 3060 (Ampere, NVAPI architecture 0x170), OpenXR simulator (Quest 3 profile), AutoSave-4 (night
street, rain), the user's settings: 1864x2016 per eye, DLSS Balanced with the Transformer model, SSR / AO / ray tracing
off, LOD preset High, Shadow Mesh Quality Low; engine stereo + engine single pass. GPU-bound: a frame is ~19 ms.

## Where the time goes (GPU per node, then per pipeline)

`vr_bench run --node-detail 0x33dda4,0x411b94,0x3401fc --pipeline-stats 0x33dda4,0x3401fc` and a shader census
(`--census --census-modes 1,4`), build/vr-bench/20261128-170829-gbuf-light-detail, *-171439-light-census:

| node | ms | what |
|---|---|---|
| RenderElements (G-buffer, both eyes, view-instanced) | 3.4-3.7 | 148 pipelines; ONE material pipeline 1.23-1.54 ms with 1575 draws a frame (bindless PS `e5b42be3711d98bf`, 3 targets, 11 sampleGrad, its parameters in a buffer); a partial depth prepass ~600 depth-only draws (0.25 ms); the rest a long tail |
| RenderLightBuffers (tiled deferred lights, compute) | 2.1-2.3 | 19 permutations, each ExecuteIndirect over its tile list (the left eye's dispatch lights both eyes, stereo_light_merge twins); the heaviest (`1d8f7c21d7457039`, 8x8 groups, light loop scalarised by WaveReadLaneFirst) 1.24 ms |
| RenderLightsIntegrate | 1.7 | per eye three fullscreen draws: the deferred ambient + SSR composite (`19fe7d5422b1206e`, 0.55 ms an eye), a half-resolution pass (`df2b39190d722b7b`, 541 wide, 0.20 an eye), a small one (`760335efc511f4bf`, 0.04) |

### The G-buffer is bound by its triangles, not its pixels

Pipeline statistics, both views of the view-instanced draws together, per frame: 1.61 M primitives in, 2.11 M vertex
shader invocations (the vertex work runs once for both views), 3.21 M primitives into the clipper (two views),
2.02 M out of it, **8.3 M pixel shader invocations for 2.53 M pixels** -- 3.3 per pixel. With ~1 M front-facing
triangles over 2.5 M pixels a triangle covers about 1.5-2.5 pixels: quad overshading (four lanes per 2x2 quad touched)
explains most of the 3.3, not overdraw.

Measured three ways:

* `CyberpunkVR_GeometryCostProbe` (same-launch A/B, *-gbuf-geomcost): every G-buffer draw skipped: RenderElements
  3.57 -> 0.02 ms (GPU frame 19.17 -> 13.69, the lighting cheaper over an empty G-buffer too); every draw with an empty
  scissor (single pass off, so each eye draws its own): 2.69 ms remain -- vertex work, primitive setup and the draws
  themselves, before any pixel.
* VRS: the foveation at 2x2 / 4x4 over 54 % of the tiles took 0.33 ms; 4x4 over 85 % of the screen 0.9 ms. The pixel
  shading is a minority of the pass.
* Resolution: DLSS Performance (30 % fewer pixels) made RenderElements 3.43 -> 3.09 ms (-10 %) and left the
  primitive count where it was (1.602 M vs 1.607 M).

**The triangle count does not depend on the resolution or on the "Level of Detail" preset.** The mesh LOD of a render
proxy comes from its streaming band: each proxy keeps the LOD of three band distances packed in a word
(sub_1422A3B90), picked by the difference between the camera's band and its own, then adjusted by sub_142280760:
forced LOD (the debug ForceLODForProxy, proxy+0xF1), and a global bias, dword_143BF7EF8 -- which only shadow views use
(the "Shadow Mesh Quality" setting: Low -> lowest LOD, Medium -> +1, High -> 0). The "Level of Detail" preset selects
the entity LOD distances (visual_controller_lod_distances.json presets, sub_140B12CB8): with crowd density Low it changed
nothing here (LODPreset Medium: 1.609 M primitives). So the scene is drawn with the LODs a desktop screen gets at the
same distance, at a fraction of its angular resolution: ~11.5 pixels a degree per eye (1081 px over ~94 degrees)
against ~32 for 1440p at 80 degrees. There is no main-view LOD knob in the engine; a bias would have to change the
streaming bands, which also decide what is loaded -- not done.

### Lighting: per pixel, never at a coarse rate

The engine binds its shading-rate image only for the G-buffer draws (and RenderBackground). The tiled light pass is
compute (no hardware VRS) and the ambient / integrate passes are fullscreen pixel shaders drawn at 1x1. Their cost
scales with pixels: DLSS Quality -> Performance took RenderLightBuffers 2.53 -> 1.64 and RenderLightsIntegrate
2.09 -> 1.19 ms. Coarse lighting on a fullscreen pass loses the silhouettes the G-buffer kept (a coarse pixel straddling
an edge gets one surface's light); it was not done.

## What was wrong, and what changed

### 1. DLSS Performance ran the slowest of all modes (`dlss_presets.rs`, `xr_dlss_preset`)

The engine leaves every sl::DLSSOptions preset at eDefault, so the DLSS library picks one per mode. The NGX hints the
port logs at the first evaluate ("[foveated-native] ... presets=") read K, K, K, M, L, K for DLAA, Quality, Balanced,
Performance, Ultra Performance and Ultra Quality: the second-generation Transformer (M, L), built for FP8 tensor math,
on the two low-resolution modes. GPUs before Ada have no FP8:

| mode (1864x2016 per eye) | preset | DLSS evaluates, ms | GPU frame, ms | fps |
|---|---|---|---|---|
| Quality | K | 2.48 + 2.44 | 21.28 | 46.4 |
| Balanced | K | 2.59 + 2.37 | 19.1 | 52.3 |
| Performance (before) | M | 5.67 + 5.34 | 23.61 | **42.0** |
| Performance (now) | K | 2.71 + 2.48 | 17.67 | **56.0** |

`xr_dlss_preset` (vrport.ini): 0 auto (default) -- Performance and Ultra Performance get K on a GPU whose NVAPI
architecture is before Ada (0x190); 1 the library's own choice; 2 K for every mode. Only presets the engine left at
eDefault are replaced, in its slDLSSSetOptions call and in the port's per-eye viewports derived from it. The log says
which: "[dlss-presets] NVAPI: GPU architecture 0x170", "presets DLAA/Q/B/P/UP/UQ 0/0/0/11/11/0".

### 2. The ambient pass's SSR merge ran with SSR off (`shader_patches.rs` group 17, `stereo_ambient_eye\`)

The port's stereo_merge twin of the deferred ambient pass (`stereo_ssr_merge_shaders.py`) takes each eye's
reflections from the eye that traced them further: it reprojects the pixel into the other eye and reads that eye's
depth, SSR confidence and colour. Its guard was "confidence below 1" -- with SSR off the confidence is 0 everywhere, so
every pixel did the reprojection for nothing. The eight SSR-composite permutations are now also built with the eye's
view direction only (`--ambient-eye-out`; the generator still reproduces the shipped merge twins byte for byte) and that
twin is bound, as an alternate, while no pipeline was set in the ScreenSpaceReflections node (0x77A100) within the last
second (`CyberpunkVR_StereoAmbientEyePatch`, default 1). Three-way A/B x3, still head: GPU frame 19.07 (the engine's own
shader) / 19.20 (merge twin) / 19.08 ms (merge-less twin), stereo agreement unchanged.

### 3. The engine's adaptive VRS barely coarsens anything in VR (`engine_vrs.rs`, `xr_vrs_adaptive_cutoff`)

ComputeShadingRateImage builds the G-buffer's rate image from each 16-pixel tile's luminance variance, coarsening (up
to 2x2) a tile below Rendering/VariableRateShading/VarianceCutoff = 0.025 (MotionFactor 0.75, ScreenEdgeFactor 1.0
beside it, all three read every frame). At this resolution 96.5 % of the tiles stayed 1x1 (the rate probe: 9718 1x1,
293 2x2 of 10064).
`xr_vrs_adaptive_cutoff` (vrport.ini, default 0.2; 0 the engine's own) is written into that ConfigVar<float> (value at
+0x30, after its name and category pointers are checked; the engine's default restored from +0x3C for 0). The tiles it
coarsens are those whose luminance barely changes -- wherever they are, unlike the foveation's fixed periphery; the two
combine (each axis the coarser). One launch, each variant against a reference captured right after it with the engine's
0.025 (`gpu_features.py --label vrs-adaptive`, build/vr-bench/20261128-183831-gpu-vrs-adaptive; two captures of one mode
differ by ~34 dB / sharpness 1.00):

| cutoff | tiles 2x2 | RenderElements | fps | luma PSNR / sharpness vs its reference |
|---|---|---|---|---|
| 0.025 (engine) | 3 % (probed in a launch of its own, gpu-vrscut-default) | | 52.2 | |
| 0.05 | 15 % | | 52.4 | 32.8 dB / 0.998 |
| 0.1 | 44 % | -0.35 ms | 53.3 | 33.6 dB / 0.996 |
| **0.2** | 65 % | -0.52 ms | 53.8 | 34.3 dB / 1.015 |
| 0.3 | 77 % | -0.58 ms | 53.8 | 31.5 dB / 1.006 |

ABAB x3 in one launch (*-gpu-vrs-adaptive-abab, no captures): 0.2 -> 54.1 / 53.8 / 53.8 fps, GPU 18.51 / 18.59 / 18.60
ms; the engine's 0.025 -> 52.5 / 52.4 / 52.4 fps, 19.05 / 19.09 / 19.11 ms: **+2.7 % fps, -0.5 ms a frame**, at the
user's settings, with no other saver on.

## The final state (the user's settings, every default)

build/vr-bench/20261128-184543-gbuf-light-final: still 52.2 fps / GPU 19.07 ms, fast yaw 51.1; stereo agreement
0.937 / 0.938 still, 0.992 / 0.988 fast yaw (as before). RenderElements 3.30, RenderLightBuffers 2.09,
RenderLightsIntegrate 1.60 ms. Launch-to-launch the scene's weather moves a frame by ±1 %: the same-launch A/Bs above
are the measurements; this run shows nothing regressed. The log names what is in force:
"[engine-vrs] VarianceCutoff 0.025 -> 0.200", "[dlss-presets] NVAPI: GPU architecture 0x170",
"presets DLAA/Q/B/P/UP/UQ 0/0/0/11/11/0".

With DLSS Performance (now preset K) the frame is 17.67 ms / 56.0 fps -- the mode to pick for frame rate on an RTX
20/30; before this change it was the slowest (42 fps).

## What is left, and why it stays

* **LOD for VR.** The G-buffer's cost is its triangles (above); a VR LOD bias needs the engine's streaming bands moved,
  which also decides what is streamed -- not a setting the port can change without its own streaming work.
* **Occlusion.** About half of the G-buffer draws leave no sample (vr-render-optimization-20261104.md); the engine
  culls with one camera for both eyes. Culling at the D3D12 boundary needs bounds the draws do not carry.
* **Coarse lighting.** The tiled light pass (compute, 8x8 groups = two waves) could skip one wave per tile in the
  periphery (at most half of a tile's cost; ~0.4-0.6 ms with the edges kept at full rate), and the fullscreen ambient
  pass could take the rate image; both lose silhouette detail where a 2x2 block straddles an edge unless the rate is
  made edge-aware from the depth first. Not done.
* **DLSS** stays the largest item (2.5 + 2.4 ms with the Transformer K at Balanced).

## Tools

`vr_bench run --node-detail/--pipeline-stats/--census`, `vr_bench ab` (`CyberpunkVR_GeometryCostProbe`,
`CyberpunkVR_StereoMergePatch`, `CyberpunkVR_StereoAmbientEyePatch`), `gpu_features.py` (ini variants in one launch with
paired captures and the rate probe), `image_quality.exe`. `tools/single_pass_tests/dxil_tool.cpp` (the DXIL assembler
the twin generators call) was rebuilt into build/single-pass-tests/Release for this tree.
