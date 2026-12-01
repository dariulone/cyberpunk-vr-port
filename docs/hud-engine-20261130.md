# The HUD drawn in the engine's frame, its OpenXR layer removed (2026-11-30)

On top of 0.2.6. RTX 3060, OpenXR simulator (Quest 3 profile), AutoSave-4, the user's settings (engine stereo,
1864x2016 per eye, DLSS Balanced, HUD panel at 1.5 m / 65.4 degrees with stereo depth, 60 degree follow cone).

## What changed

Until 0.2.6 every HUD channel (main, interaction, Basilisk, surveillance, hit marker, the vehicle's map) was an
`XrCompositionLayerQuad` of its own: the canvas was copied into a swapchain per channel, and the runtime composed the
quad over the projection. **That layer is gone**: `cvr-xr/src/hud_quad.rs`, `src/Runtimes/HudQuad.cpp`,
`include/Runtimes/HudQuad.hpp`, the five quads and the minimap quad among the manager's frame objects, the
`HudLayersIn/Out` of the cycle's end (its layer array shrinks from 1 + 2 x 6 + 3 to 1 + 3), the HUD's GPU profile
hold of `cpp_services.rs`, `CyberpunkVR_HudSubmitRing`, the C++ frame loop's quad code and `tools/hud_submit_tests`.
The layers left are the projection (or the menu's quad), frame generation's statistics panel and the VR settings
panel with its ray -- none of them the HUD.

The same canvases (cvr-gpu `hud_panel.rs`: the engine's own separate HUD windows, styled with brightness, shadow and
glow) are now drawn as panels of the tracking space **into the picture itself**:

* **The engine's frame** (`cvr-render/src/hud_frame.rs`, engine stereo, frame generation off). The frame's final 2D
  node (RVA 0x4172C8) binds the swapchain's back buffer in MAIN's view and draws the composed frame into it; that bind
  marks its list with the pose identity the frame was rendered from (`cvr_pose_node_current`, the label the capture
  uses for the same image). At the list's Close -- nothing of the engine's follows on it -- the panels are drawn into
  both halves, each through its eye (the located eye rebased onto the label's head). The capture, CAS, the depth layer
  and the monitor all get the frame with its HUD.
* **The eyes' images** (frame generation, VRCAM, AFW, mono, or a captured frame the engine's list did not draw into):
  the panels go into each eye's swapchain image after its copy, through the projection view it is submitted with, at
  the head located for the display time. A generated frame gets its HUD drawn, not interpolated.

Each captured frame carries whether the HUD is in it (`xr_capture_state` `hud`, through the frame generator's
selection), so it is drawn exactly once. Placement (follow cone, body follow, head-locked channels, the scanner on the
gaze line, interaction depth anchor, clearance, hands, stereo depth or infinity) moved unchanged into
`cvr-body/src/hud_place.rs` (7 tests). The panel shader (`space_quad.rs` `PSPanel` / `space_quad_panel.dxil` from
rust/shaders) blends premultiplied colour with four taps of half the pixel's footprint over a 4-level mip chain of the
canvas (the projected map is drawn 3-4 times smaller than its canvas); two WARP tests compare its HLSL and DXIL and
check the blend and the frustum.

Exports kept: `CyberpunkVR_HudPoseDebug` (+Seq), `CyberpunkVR_HudSubmittedFrames`,
`CyberpunkVR_VehicleMinimapProjected`. Removed: `CyberpunkVR_HudSubmitRing`.

## Found on the way

1. **The Present node is not the frame's.** 0xBF60F0 binds the back buffer too, but on lists other code records
   there, with no pose label: drawn there, the panels used the last located head, and a head step showed the HUD
   jumping ahead of the world by 5 frames. The final 2D node's bind carries MAIN's label; with it the HUD steps with the
   world in the same frame (`steps` bursts of 12 and 50 degrees).
2. **The map on the windshield.** The layer chose the map's place from the wheel's anchor and waited for the canvas
   of the matching style; on entry that left the map out for several frames. The place now follows the canvas's own
   style (the HUD tile until the windshield picture is made, then the hood), so the map is never missing.
3. **Frame generation off again.** Canvases held for the eyes' images were never let go when the engine's list took
   over: the capture ran out of slots and the HUD vanished. They are now held per submit allocator and released when it
   is reused (or at once on the game's queue).

## Checked (OpenXR simulator, composed preview of both eyes)

Side by side with the unmodified 0.2.6 (the layer), the same launches and poses:

| scene | result |
|---|---|
| on foot: straight, 12 / 28 / 50 degrees, 50 down 20, back, body follow, 10 degree cone | same place, size and colour |
| settings: no stereo depth, 0.7 m, 100 degrees, brightness 2.5, shadow/glow 2, per-element layout, panel off | same |
| interaction prompt at the car door: distance 1 m, 45 degrees, panel off, 40 degree cone, anchor, clearance, mono | same |
| scanner open: centre, turned, 0.8 m, mono | same |
| car: 0 / down 12 / +25 / -25 degrees, map projected over the hood (`VehicleMinimapProjected` = 1) | same |
| bike: map over the bars | shown |
| weapon drawn, wanted level, level-up, VR menu, pause menu | shown / hidden as before |
| frame generation on, off, on again; its statistics overlay | HUD in every frame |
| VRCAM (engine stereo off), AFW (falls back to mono without PDAFWPlugin.dll) | HUD in both eyes |

**Flicker.** `tools/vr_bench/hud_flicker.py` over bursts of 40-64 consecutive composed frames (each region of the HUD
against the burst's median, and frames that differ from both neighbours while those agree): standing, in the car, on
the bike, frame generation on / off / on, wanted level, scanner, VRCAM, AFW -- no one-frame blink, the largest
deviation from the median 1-4 of the HUD's 30-110 edge contrast (the engine's own anti-aliasing noise; the layer
measured the same). Entering and leaving the car (64-frame bursts across the mount): the HUD and the map in every
frame. Leaving the pause menu: the HUD comes back 3 frames after the world, together with the player's arms (the
game's own first frames out of the menu; the layer waited for the same fresh canvas).

**Cost.** `vr_bench run` one launch each: still 51.1 fps / GPU busy p50 19.04 ms (new) against 50.8 fps / 18.95 ms
(0.2.6); fast yaw 52.0 / 52.4 fps -- inside the ±1 % launch-to-launch spread. The stereo agreement's share of pixels
over 32/255 went 0.37 % -> 1.28 %: the HUD is now in the compared images (at 1.5 m it has its own disparity), the
scene is unchanged.

## Limits

* The text is sampled at the eye texture's resolution (the compositor sampled the layer at the display's); the
  4-tap panel shader and the canvas mips keep it from aliasing, but small text is slightly softer than on the layer.
* The pause-menu exit was not compared frame by frame with the layer (reasoned from the shared 300 ms canvas rule).
* Pre-existing, unchanged by this work: `stereo_depth::tests::a_midpoint_depth_moves_along_the_motion_vectors_on_warp`
  fails on clean 0.2.6; `tools/hud_tests` does not compile on clean 0.2.6 (it uses `windshieldMap`, `MaskNative` and
  `Latest(channel, completed)`, which the C++ `HudPanel.hpp` lacks).

## Tools

`tools/vr_bench/hud_session.py` keeps one launch running between commands (ini values, dev commands, head poses,
pictures, bursts, bursts across a dev command, a key held during a picture, exports read and waited for);
`tools/vr_bench/hud_flicker.py` reads a burst (numpy).
