See `CONTRIBUTING.md` for repository layout, `cargo xtask` build entrypoints, and test/benchmark harnesses.

# VR live validation

- A normal `launch_game` call only opens the launcher or executable. It is not the save autostart path.
- For an owned autostart, stop any existing `Cyberpunk2077.exe`, make the OpenXR Simulator active with `register-runtime.ps1` using the absolute `openxr_simulator.dll`, then run `py -3.13 -B tools/quickboot_tests/launch_to_save.py --timeout 300 --save <save> --simulator <absolute openxr_simulator.dll>`.
- QuickBoot clicks `Start Game`, waits for native loading readiness, loads the latest save or the named save, confirms the loading screen through the simulator and reports `world_ready` with fresh HUD frames.
- Scope validation uses automatic weapon sights. Do not treat trigger input as aiming and do not fire into the test scene. Equip one test weapon at a time, keep the input neutral, and solve that weapon's own hand position and orientation so its scope sits at the right eye. Weapon heights, scope relief and mounts differ between profiles, so never reuse one eye position for another sight. After alignment, move the simulator HMD a small amount left and right and compare the reticle with the eye line.
- Capture the actual stereo result through `from simxr import Sim` and `Sim.shot(path, eyes='both', eye_size=0, fmt='jpg')`. `screenshot.bmp` and `capture_preview.py` are mirror or window diagnostics and are not the primary scope evidence.
- A current shader validation album must never reuse pre-change eye captures. Store the current DLL/run identity with the images and leave a profile unverified when its weapon or attachment cannot be installed in the live fixture.
- Restore simulator pose and controller bytes after every capture, release all inputs, and close the owned game before switching or deploying.

# H3VR2 reverse-engineering & C++ hand pose / animation generation

- Before designing or tweaking VR gunplay, reload choreography, or hand poses/animations, check the local H3VR2 reference first instead of guessing:
  - Repo gunplay study: `docs/h3vr-gunplay-20261130.md`.
  - Local H3VR2 package (Unity 6000.3.3f1 `HDOG` archive + APK with authentic `HandPoseAsset`, `GrabPoint`, `MagazinePalming`, and `Transform` data): `C:\Users\lone33\Desktop\Hot_Dogs,_Horseshoes_&_Hand_Grenades_2_RUS_Multi_Install_v200502+20261029D (2).zip`.
  - Local IL2CPP dump (`libil2cpp.so` ARM64, `types.tsv`, `fields.tsv`, `methods.tsv`, `global-metadata.dat`): stored under `C:\Users\lone33\.gemini\antigravity\brain\52b2452b-b447-4e9d-8e3b-25f556486f8a\scratch\h3vr2_dump\`.
- Always build/solve hand poses and multi-stage animations in a **compiled C++ generator** (e.g. `tools/dual_mag_generator/dual_mag_baker.cpp`, `tools/belt_tests/bake_pin_contact.cpp`) using the real skinned Cyberpunk FPP hand mesh (`a0_000_pwa_fpp__full_l/r`) and real LOD0 prop/weapon/grip meshes (`PinMesh` / `PinBody` + `distanceExact`).
- Uncook FPP hand meshes exclusively with `~/.dotnet/tools/cp77tools.exe uncook ... -gp <GameRoot>` (never WolvenKit `MeshOnly`, which strips bone rotations and yields `bindError ~134 mm`). Assert `HandMesh::bindError(rig) < 0.001` (`0.00 mm`) before optimizing.
- Always render and visually inspect a multi-view offline preview (including a close-up on the thumb and index finger with magenta clipping highlights) BEFORE compiling the DLL or testing live in VR. Keep the thumb in a natural, consistent anatomical branch across all stages (no twisting/hooking).
- In `simxr` live tests, orient the free hand palm toward the target (`quat_ypr`: `roll > 0` rolls top to the right; for left hand palm-up toward a pistol magwell use `roll ≈ -82°`).
- Full step-by-step runbook (HDOG/UnityFS/TypeTree decoding, `cp77tools` → `HMS1`, C++ solver & renderer, `reload_data.json` + Lua wiring): `.agents/skills/h3vr2-pose-generator/SKILL.md`.

