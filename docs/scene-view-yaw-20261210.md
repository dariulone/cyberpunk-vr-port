# Another mod's scene turns the view: `VRSetSceneOwnsCamera`

Status: built (§7). From 0.2.9 (`d0b863ba`). For mods that play animated scenes on V's own body in a workspot,
seen in first person.

## 1. The problem

In a workspot (scene tier 1) the view's heading is V's entity yaw. Some clips turn V's skeleton away from the entity,
so the player sees what is behind V's back while V's face, and the other actor, are behind the player.

Measured with such a mod in a headset (2026-12-10, 0.2.8.5), a two-actor seated animation, V and an NPC:

| | V's entity yaw | V's head faces | The camera faces |
|---|---|---|---|
| The clip playing | 175.7° | -13.4° | -176° |

The NPC's head stood at -19° from V's head. The mod wrote its camera component level at -20°, and the view still
faced the entity: `patch_camera.rs` takes the yaw from `CyberpunkVR_EngineBodyYaw` in this branch, whatever the camera
carries (lines 986-991).

The gap is the clip's own, so nothing on the game side closes it:

| Turned by the mod | Entity yaw | V's head | Gap |
|---|---|---|---|
| The workspot host, 180° | 175.7° | -15.4° | ~171°: a playing workspot does not follow its host |
| V's entity, 180° (a teleport in place) | -4.3° | 162.2° | ~167°: the skeleton turns with the entity |

Whatever turns the scene turns the entity with it, and the view follows the entity.

## 2. What the port does today

`patch()` picks the view's yaw three ways (`patch_camera.rs:915-1016`):

| Branch | When | Yaw |
|---|---|---|
| Body tracking | `cvr_body_read_tracking_yaw` answers; never in a workspot (`roomscale_move.rs:828`) | the tracked body's yaw + `scene_stick_yaw_rad` |
| Native MAIN | `use_native_main_heading`: mounted, scene tier 2-5, not a device or braindance | the pre-write MAIN heading + stick − `taken` |
| On foot | otherwise; a workspot is here (`g_VRLocomotionState == 9`) | `EngineBodyYaw` + stick − `taken`, held to `RESUME_VIEW` (998-999) |

In the on-foot branch `quat` is the engine's pre-write MAIN (721-738); its yaw (961) is overwritten by `EngineBodyYaw`
(986-991, `ViewYawFromEngine` defaults to 1). `g_VRLocomotionState` is the game's `PlayerStateMachine.Locomotion`
(`cvr-ffi mechanics/vrik.rs:117`), 9 from `WorkspotEvents.OnEnter` (`locomotionTransitions.swift:758`), entered on
`WorkspotGameSystem.IsActorInWorkspot`: a workspot another mod spawns counts.

### 2a. What the port already does with a scene that owns V

- **A workspot stands the VR body down.** `pose_hook.rs:405` (`pose_unmounted_workspot`) suspends VRIK, so the clip
  owns V's body; the snap turn and the body-yaw follower are released (`on_foot_delta_head.rs:47-55`), and body
  tracking is off (`roomscale_move.rs:828`). Nothing here needs adding for another mod's workspot.
- **A game scene that turns the player's camera is followed, smoothed.** In tiers 2-5 `use_native_main_heading` makes
  the heading the camera's own, captured in LocateCamera from the located camera (`locate_camera.rs:720-779`), and in
  tiers 4-5 the FPP comfort filter (`xr_scene_cam_comfort_deg`, `patch_camera.rs:938-949`) takes the scene's turn in
  smoothly. Leaving goes through `RESUME_VIEW`, so the view does not jump.
- **That switch is one predicate**, `cvr_camera::frames::use_native_main_heading(mounted, tier, device,
  external_scene)`, read by `patch_camera.rs:773` and `locate_camera.rs:674`, `:850`.

So the port's answer to "a scene turns V" is already "the view takes the scene camera's heading". A mod's workspot
scene misses it only because the tier is the game's (a native `sceneTier` property set by quest scenes,
`player_camera_state.rs:65`), which no mod can set cleanly.

Other ways in that do not work for a mod:

- **`CyberpunkVR_EngineBodyYaw*`.** Written by the port every frame.
- **The scene stick yaw.** Integrated from `g_lookStickX`, off by default (`xr_scene_stick_yaw_dps = 0`).
- **The snap-turn queue.** Dropped in a workspot (`on_foot_delta_head.rs:47-55`).
- **`VRSceneCamera(active, pose)`.** It does make a scene camera's aim the base (`g_bdActive`, `BdSceneBaseInPatch`,
  `patch_camera.rs:1022`), but it is the braindance gate: the port's own CET mod drives it every tick and turns it off
  whenever no game scene owns the camera (`CyberpunkVRPort_ForceFPP/init.lua` 822-880), and it opens the braindance
  camera hunt, lens and fov paths (some 40 readers of `g_bdActive`). Another mod calling it would fight that mod
  every frame.

## 3. The feature: the mod's scene taken as the port's own

One global native, in the live table `NATIVES` of `rust/crates/cvr-ffi/src/natives.rs` beside `VRMenuCapture`
(`src/Natives/Registration.cpp`'s table is compiled out under `CVR_RUST_VRIK`, the default):

```
native func VRSetSceneOwnsCamera(on: Bool, comfort: Bool) -> Bool   // false outside a workspot
```

- **One more input to `use_native_main_heading`**: `mod_scene`, true while the flag is held and the player is in a
  workspot (`g_VRLocomotionState == 9`). Not tied to the tracking origin: the heading is the camera's, in the world,
  and the origin moves on every recenter, a headset taken off and put back on included. Passed at its three call sites
  (`patch_camera.rs:773`, `locate_camera.rs:674`, `:850`) and `room.rs:235`'s C wrapper, so every reader agrees.
- **The mod writes the heading it wants on its camera**, as a quest scene animates its camera joint: for
  example a level camera at V's face, turned at each clip.
- **`comfort` routes the turn through the FPP comfort filter**: `Compose::fpp_comfort_wanted()` also answers true for
  a held flag with `comfort`. The filter is for a camera that moves continuously: it holds the view while the heading
  stays within `xr_scene_cam_comfort_deg` (30° by default), eases it past that, and takes a jump over `cut_deg` (35°)
  as a cut. A mod that turns its camera in steps (once per clip) passes `false`: a step under 30° would never reach
  the view.
- **Leaving is a cutscene's leaving**: the flag drops with the workspot, and `RESUME_VIEW` carries the last yaw over,
  as after a dialogue scene. A clear inside the workspot takes effect when it ends: dropped earlier, the on-foot
  workspot branch would take `EngineBodyYaw` and the view would snap by the whole gap this exists to close.
- **Checked where it is read**, inside `patch()` and LocateCamera, not only when the native is called: a flag that
  outlived the workspot by a frame would hold the native heading on foot. A workspot's end (a load included) drops
  it; a mod that forgets to clear cannot leave the view on its camera.
- **One read, never half-updated.** The native runs on the game thread, `patch()` on the camera thread, which can
  change between frames (642-646). The flag, `comfort` and a per-set generation go in one
  `AtomicU64`; a stale drop compares the whole word, so it never takes a newer set. `patch()` and LocateCamera
  each read it once per frame, so the heading and the comfort filter cannot disagree inside one frame.
- **Nothing else changes with it.** The tier is untouched, so VRIK's cutscene suspension, the stick gate and the
  tier-gated input stay as they are; the workspot already suspends VRIK.

**The live check**: LocateCamera's located camera (`base_q`, `locate_camera.rs:660-668`) carries the yaw a mod writes
on the FPP camera component's local transform, as it carries a quest scene's animated camera joint. Measured in a
headset (§7).

## 4. Where the code goes

| File | Change |
|---|---|
| `rust/crates/cvr-ffi/src/natives.rs` | `VRSetSceneOwnsCamera` in `NATIVES` |
| a new `rust/crates/cvr-camera/src/scene_owns.rs` | the pure word: `pack`, `read`, `stale` and `take` with the workspot rule, tested |
| a new `rust/crates/cvr-rig/src/vrik/scene_owns_camera.rs` | the `AtomicU64`, the native's body, `current()` / `held()` that drop a stale flag |
| `rust/crates/cvr-camera/src/frames.rs` | `use_native_main_heading` takes `mod_scene` |
| `rust/crates/cvr-rig/src/vrik/patch_camera.rs`, `locate_camera.rs` | pass it; `fpp_comfort_wanted` reads `comfort` |
| `rust/crates/cvr-ffi/src/room.rs` | its C wrapper passes `false`: its C++ readers are not built under `CVR_RUST_VRIK` |

## 5. Tests

- Pure, in `scene_owns.rs`: `use_native_main_heading` true with `mod_scene` at tier 1; the flag not held outside a
  workspot; the workspot's end drops it on the first frame it is read, and a drop never takes a newer set; `comfort`
  reaches `fpp_comfort_wanted` only with the flag held.
- Live, OpenXR simulator: V in a workspot, a mod's camera component turned 180° from the entity,
  `VRSetSceneOwnsCamera(true, false)`; MAIN's yaw follows the component within 0.5°. With `comfort`, the component
  swept steadily through 90° over 3 s is eased in, not taken frame for frame. Leave the workspot; MAIN's yaw does not step on
  the frame it ends, nor on the frame after.

## 6. What a calling mod does

- Calls `VRSetSceneOwnsCamera(true, comfort)` while its scene runs, and again until it answers true: the call is
  refused until `WorkspotEvents.OnEnter` has put the player in state 9, which can be a moment after the mod starts the
  workspot. It asks again after any re-mount, since leaving the workspot drops the flag; a repeated call while held
  changes nothing and logs nothing, so calling it every tick or every half second is the simple way.
- Writes the heading it wants on the player's FPP camera component, e.g. level at V's face.
- Calls `VRSetSceneOwnsCamera(false, false)` when the scene ends. Inside the workspot it holds until the workspot ends,
  so the view leaves through `RESUME_VIEW`.
- Looks the native up at runtime and does nothing when it is absent, for older ports.

## 7. Status

Built on 0.2.9. Run in a headset on the same change over 0.2.8.5 (game 2.5), 2026-12-11: a clip change put V's face
177° from the view; the mod turned its camera to V's face and the view followed, once per clip. The port log showed the flag
set for each workspot and dropped between them, the mod setting it again by itself. That run asked for `comfort`; the
175° turn was taken as a cut, and a mod turning once per clip now passes `false` (§3).

Not done: the OpenXR-simulator test of §5 and the overlay debug line.
