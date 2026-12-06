---
name: h3vr2-pose-generator
description: >-
  Use this skill whenever reverse-engineering H3VR2 mechanics/animations/poses
  from the local HDOG/APK/IL2CPP dump or building/updating a compiled C++
  real-hand-mesh pose & animation generator for CyberpunkVRPort (magazine
  palming, reloads, weapon/prop grips, finger poses, and live palm-aligned VR
  verification).
---

# H3VR2 Reverse-Engineering & C++ Real-Hand-Mesh Pose Generator

This runbook captures the exact, verified pipeline for extracting authentic interaction mechanics and 26-bone hand poses from H3VR2 and baking collision-free 19-bone Cyberpunk 2077 FPP hand poses in compiled C++.

---

## 1. H3VR2 Reference Sources on This Machine

- **Repo gunplay reverse-engineering doc**: `X:\CyberpunkVRPort\docs\h3vr-gunplay-20261130.md`
- **H3VR2 game archive (Unity `6000.3.3f1`)**:
  `C:\Users\lone33\Desktop\Hot_Dogs,_Horseshoes_&_Hand_Grenades_2_RUS_Multi_Install_v200502+20261029D (2).zip`
  - `mr.com.rustltd.h3vr2/footlong.base.hdog` (~2.56 GB, contains all weapon/magazine/glove `UnityFS` bundles)
  - `mr.com.rustltd.h3vr2.apk` (~121 MB, contains `assets/bin/Data/data.unity3d`, `global-metadata.dat`, `libil2cpp.so`)
- **Pre-dumped IL2CPP metadata & binary**:
  `C:\Users\lone33\.gemini\antigravity\brain\52b2452b-b447-4e9d-8e3b-25f556486f8a\scratch\h3vr2_dump\`
  - `types.tsv`, `fields.tsv`, `methods.tsv`, `global-metadata.dat`, `libil2cpp.so` (ARM64)
  - **ARM64 ELF address mapping**:
    - `.text` (`PT_LOAD` `flags=0x5`): `file_offset = VA - 0x4000`
    - `.rodata` (`PT_LOAD` `flags=0x4`): `file_offset = VA`
  - Python `capstone` is installed in `py -3.13` for instant ARM64 disassembly.

---

## 2. Decoding H3VR2 `HDOG` Archives, `UnityFS` Bundles & `HandPoseAsset`s

### 2.1 `footlong.base.hdog` Binary Format (`Footlong.Content.PackedFile`)
1. **Header**: 5-byte magic `b"HDOG\x00"`, immediately followed by a standard **gzip** JSON manifest containing:
   - `AssetToBundleMap`
   - `BundleDependencyMap` (maps any item bundle like `footlong.base_GPistol_9mm_17rd_Magazine` to its `footlong.base_dedup_*` bundles where shared `HandPoseAsset`s live!)
2. **Entry table (footer)**:
   - Seek to `file_size - 8`, unpack `<II` → `(entry_count, table_offset)`.
   - Seek to `table_offset`. Repeat `entry_count` times:
     - `offset, length` = `<II`
     - `name` = `.NET BinaryReader` 7-bit-encoded length prefix + UTF-8 string
     - `file_type` = 4 ASCII bytes (`INFO`, `UABP`, `UABR`)
3. **Temp disk hygiene**: Because `footlong.base.hdog` is deflate-compressed inside the ZIP, extract it to a temp path (e.g. `X:\cvr-tmp\footlong.base.hdog`), slice out ONLY the needed `UABR` bundles + their `BundleDependencyMap` dedup bundles, and immediately delete `X:\cvr-tmp\footlong.base.hdog`.

### 2.2 Unpacking Unity `6000.3.3f1` `UnityFS` & `SerializedFile` (ver 22)
- **`UnityFS` (ver 8, flags `0x243`, LZ4HC block compression)**:
  - Header: null-terminated `sig`, `>I ver`, `pv`, `pr`, `>QIII (size, c_bs, u_bs, flags)`.
  - Align `pos = (pos + 15) & ~15` for `ver >= 7`; if `flags & 0x200`, align again after reading `blocksInfo`.
  - Pure-Python LZ4 block decompression (no external `lz4`/`UnityPy` needed) decompresses both `blocksInfo` and each block where `(bflags & 0x3f) in (2, 3)`.
- **`SerializedFile` (ver 22, `enableTypeTree = True`)**:
  - Bytes `0..20`: legacy `>IIIIB` + 3 reserved bytes.
  - Bytes `20..48`: `>IQQQ (meta_sz, file_sz, data_off, unknown)`.
  - Read `unity_ver` (cstring), `target_plat (i32)`, `has_tt (u8)`, `ntypes (i32)`.
  - Each TypeTree node is **32 bytes**: `HBBiiiiiQ (nver, lvl, tflags, t_off, n_off, bsz, idx, mfl, ref_idx)`, followed by string buffer (bit 31 set = Unity common string table) and `ndep (i32) + ndep*4`.
  - Because TypeTrees are embedded, every `GameObject` (`cid=1`), `Transform` (`cid=4`), and `MonoBehaviour` (`cid=114`: `GrabPoint`, `MagazinePalming`, `MagPalmInteraction`, `HandPoseAsset`) parses self-descriptively byte-for-byte.
  - External CAB references (`m_FileID = 1, 2, ...`) appear as `archive:/CAB-.../CAB-...` strings inside the metadata region `[0..data_off]`.

### 2.3 H3VR2 `Footlong.HandPose` 26-Bone Layout (OpenXR `XRHandJointID`)
- `boneCount = 26`:
  - `0 = Palm`, `1 = Wrist` (in `GrabPoint` local space; `0` and metacarpals `2, 6, 11, 16, 21` are children of `1 = Wrist`)
  - `2..5` = Thumb (`Meta`, `Prox`, `Dist`, `Tip`)
  - `6..10` = Index (`Meta`, `Prox`, `Inter`, `Dist`, `Tip`)
  - `11..15` = Middle, `16..20` = Ring, `21..25` = Pinky
- Unity coordinates: `+X = right`, `+Y = up`, `+Z = forward`; finger flexion is about local `+X`, bone axis is `+Z`.
- Always visualize the H3VR2 3D skeleton + prop transforms (`_secondaryMagPositionLeftHanded`, `_insertStart*`, `_insertEnd*`) in orthographic Front/Side/Top views before translating the choreography to Cyberpunk's rig!

---

## 3. Cyberpunk 2077 Real-Hand-Mesh C++ Pose Generator

> **Hard rule**: All computationally heavy floating-point skinning, BVH/SDF/exact-triangle distance queries, optimization, and rasterization MUST be implemented and run in **compiled C++** (MSVC `cl.exe /O2 /std:c++20 /EHsc`). Python/PowerShell may only unpack files, invoke the compiled `.exe`, stitch preview PNGs, and write JSON/Lua outputs.

### 3.1 Extracting the Real Skinned Hand Mesh (`bindError = 0.00 mm`!)
- **NEVER use WolvenKit `uncook` with `meshExportType: "MeshOnly"`** for rigged hands — it writes identity 3×3 rotations into glTF `inverseBindMatrices`, breaking skinning (`bindError = 133.77 mm`).
- **ALWAYS use `cp77tools.exe`**:
  ```powershell
  $cli = Join-Path $env:USERPROFILE '.dotnet\tools\cp77tools.exe'
  & $cli uncook 'C:\Program Files (x86)\Steam\steamapps\common\Cyberpunk 2077\cyberpunkvrport\archive\cyberpunkvrport.archive' `
      -o $outDir -gp 'C:\Program Files (x86)\Steam\steamapps\common\Cyberpunk 2077' `
      -r 'a0_000_pwa_fpp__full_[lr]\.mesh$'
  ```
- Unpack the resulting `a0_000_pwa_fpp__full_l.glb` / `_r.glb` to `HMS1` (`hand_l.bin` / `hand_r.bin`, same binary schema as `tools/grasp_tests/handmesh.py` — pure `struct` unpacking in stdlib Python, no `numpy` required).
- Load in C++ via `tools/belt_tests/pin_hand.hpp` (`hand::Rig::load("tools/grasp_tests/rig.txt")` + `hand::HandMesh::load(...)`) and **assert `M.bindError(rig) < 0.001` (`0.00 mm`)**!

### 3.2 Extracting Real LOD0 Weapon / Prop / Magazine Meshes
- Extract target `.mesh` files via WolvenKit MCP `find_and_extract` and convert to `.mesh.json` via `cr2w_to_json`.
- Load in C++ with `tools/belt_tests/pin_mesh.hpp` (`PinMesh::load(path, true)` + `PinBody::buildField()`).
- **Include ALL colliding geometry in every stage** (for dual-mag reload: BOTH magazines AND the real pistol grip mesh `w_handgun__constitutional_unity__base1_01.mesh.json` at its exact weapon-space transform — check `boneRigMatrices` to verify origin alignment).

### 3.3 C++ Real-Skin Solver & Anatomical Discipline
Reference implementation: `X:\CyberpunkVRPort\tools\dual_mag_generator\dual_mag_baker.cpp`
1. **Verify coordinate axes first** by rendering the baseline calibrated pose (`00_single_ref`, e.g. `unity_mag_left_d000`) with the real prop + grip meshes before writing finger targets!
   - For `WeaponLeft` (`bone 26`) in `LeftHand` (`bone 23`) palm frame (`d` = along fingers, `t` = across toward thumb/index, `n` = out of palm):
     - `+X_slot ≈ +n` (up, basepad → feed lips)
     - `+Y_slot ≈ +d` (forward, toward muzzle/fingertips)
     - `+Z_slot ≈ +t` (LEFT in weapon space = **Thumb + Index side** of left hand)
     - `-Z_slot ≈ -t` (RIGHT in weapon space = **Middle + Ring + Pinky side** of left hand)
2. **Two-stage optimization per finger**:
   - Stage 1: Coarse global grid sweep using the fast 2 mm voxel SDF (`exact = false`) so no finger gets trapped on the wrong side of a thin wall.
   - Stage 2: Fine coordinate pattern search down to ~0.4° using **`distanceExact`** (`exact = true`, exact triangle-to-vertex distance) with a `+0.5..0.6 mm` safety margin so real-mesh penetration drops to **0 vertices**.
3. **Strict thumb anatomical bounds (anti-twist / anti-hook)**:
   - Seed from a straight-thumb pose (e.g. `unity_mag_left_d000`, NOT a closed fist).
   - Enforce tight anatomical bounds matching H3VR2 (`mcp ∈ [4°, 20°]`, `ip ∈ [0°, 16°]`, `|roll| ≤ 8°`, `|abd - abd0| ≤ 8°`) and lock `(elev, away)` to **one consistent side/branch** (e.g. `elev ∈ [20°, 36°]`, `away ∈ [32°, 50°]`) across ALL stages of a multi-stage animation so the thumb stays straight, natural, and jump-free.
   - Target contact using the **distal thumb pad** (`0.5 * (bone[10].p + tip[0])` at ~11 mm thumb radius), NOT minimum distance over all thumb vertices (which mashes the thenar base into corners).
   - If a prop forces the thumb to twist away, adjust the prop's slot offset (`+Y_slot` forward / `+X_slot` up) so it clears the thumb metacarpal instead of torturing the thumb joints.

### 3.4 Mandatory Offline Multi-View Visual Inspection
- Render **5 orthographic Z-buffer views** per pose (color-coded by finger, **bright magenta** on any vertex with `d < -1.2 mm`):
  1. Palm / Front view (`-n`)
  2. Back-of-hand view (`+n`)
  3. **Thumb / Index close-up** (`-t`, tight extent `0.25 m`)
  4. **Pinky / opposing side** (`+t`)
  5. 3/4 player-POV angle
- Stitch all rows (including `00_single_ref`) into a single PNG and **inspect it with `read_file` BEFORE compiling the game DLL or running VR**. Check:
  - Zero magenta clipping on fingers, props, and pistol grip.
  - Straight, natural thumb (zero twisting/hyperextension).
  - Correct finger-to-prop roles (e.g. index in the V-gap holding fresh mag, old mag clamped between fingers).
  - Consistent joint branch across consecutive animation stages.

---

## 4. Wiring into CyberpunkVRPort & Live VR Verification

1. **Pose data sync**:
   - Write baked 19-bone `Left*` quaternions into `rust/crates/cvr-ffi/src/mechanics/reload_data.json` (`poses` map — embedded via `include_str!` in `reload_data.rs`).
   - Mirror each pose to `mods/cet/CyberpunkVRPort_Reload/reload/poses/<name>.lua`.
   - Keep `SlotParams` in `reload_mag.rs` (`palm_outer_slot` / `palm_inner_slot`) numerically identical to the C++ baker.
   - Add/run unit tests: `cargo test --manifest-path X:\CyberpunkVRPort\rust\Cargo.toml -p cvr-ffi --all-features --lib reload_mag::tests -- --nocapture`.
2. **Release build & deploy**:
   - Build from `X:\CyberpunkVRPort\rust`: `cargo xtask build --config Release`
   - Built binaries land in `X:\CyberpunkVRPort\build\patchday\sdk25-build\bin\red4ext\plugins\cyberpunkvrport\Release\cyberpunkvrport.{dll,pdb}`.
   - Stop `Cyberpunk2077.exe` first, then deploy to `C:\Program Files (x86)\Steam\steamapps\common\Cyberpunk 2077\cyberpunkvrport\`.
3. **Live VR testing with `simxr` (palm-aligned hands!)**:
   - In `tools/sim_harness/simxr.py`, `quat_ypr(yaw, pitch, roll)` rotates top (`+Y`) toward the right (`+X`) for `roll > 0`.
   - At `roll = 0`, the left hand's palm faces RIGHT (`+X`), leaving a held magazine horizontal. To turn the **left palm UP toward a pistol magwell**, use **`roll ≈ -82°`** (e.g. `lypr = (20.0, 18.0, -82.0)`).
   - Proven Unity belt-mag pouch grab coords (`mode='body'`): `pos=(-0.14, -0.66, -0.10)`.
   - Capture stereo shots via `Sim.shot(..., eyes='both', eye_size=0, fmt='jpg')`, inspect zoomed crops + `magwell state` telemetry for every stage, and stop `Cyberpunk2077.exe` afterward.
