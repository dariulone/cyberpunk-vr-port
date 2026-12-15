# Contributing

## Repository Map

Active runtime development lives in the `rust/` Cargo workspace (`rust/crates/*`, with compiled GPU shader passes under `rust/shaders/`):

- `cvr-ffi`: plugin entry point, standalone `XINPUT9_1_0.dll` loader attach, native script hooks, class definitions, HUD panel natives, and all owned gameplay mechanics (`mechanics/`).
- `cvr-rig`: VRIK skeleton/arm/leg/body solver, camera hooks (`locate_camera`, `patch_camera`, `pose_hook`, `roomscale_move`), input translation, weapon handling, and physical hand collision (`physhands/`).
- `cvr-render`: D3D12 stereo pipeline, VRS (`rate_foveation`, `fixed_vrs`), foveated DLSS/FSR, eye gaze tracking, overlay panels, framegen, and runtime diagnostics.
- `cvr-gpu`: D3D12 HUD panel render pipeline, world markers, reflex sight shaders, and GPU stage profiling.
- `cvr-body`, `cvr-camera`, `cvr-input`, `cvr-physhands`, `cvr-settings`, `cvr-xr`, `cvr-engine`, `cvr-host`, `red4ext-abi`: pure-Rust domain libraries, OpenXR session management, settings persistence, and ABI primitives.
- `xtask`: repository automation for SDK preparation, CMake/Rust builds, shader compilation, and release packaging.

Top-level `src/`, `include/`, and `mods/` contain the C++ boundary layer (D3D12/OpenXR runtime glue, FBT C++ solver, native shims), legacy sources being retired as the Rust migration progresses, and game assets (`mods/archive/cyberpunkvrport.archive`, `mods/config/`, `mods/tweaks/`). Check `CMakeLists.txt` and `cmake/RustBuildEmptySources.txt` to confirm whether a C++ source file is compiled into the shipping plugin (`CVR_RUST_VRIK=ON`).

Packaging rule: `mods/archive/` ships a single combined `cyberpunkvrport.archive` (do not add extra `.archive` files alongside it).

Before starting larger changes, check recent `main` history and related issues or PRs, as module boundaries move quickly.

## Build, Package & Deploy

Plugin builds, pinned `RED4ext.SDK` patching, shader compilation, and release packaging are driven by `xtask` inside `rust/` (using the toolchain pinned in `rust/rust-toolchain.toml`):

```powershell
cd rust
cargo xtask                   # lists available build, dist, sdk, and shaders tasks & flags
cargo xtask build --config Release  # prepares the patched SDK, configures CMake, and builds the plugin + loader
cargo xtask shaders           # compiles Rust/HLSL shader passes into DXIL binaries
cargo xtask dist              # builds and stages a complete release package
```

### Building the Monowire assets

Before `cargo xtask dist`, generate the meshes, wrist guide and contact effects if your base archive
doesn't already include them. Use Python 3.10+ with NumPy and WolvenKit CLI (tested with 9.1.1 on .NET 10).
From the repository root, set `$game` to the game directory, `$wk` to the CLI executable, `$base` to
`cyberpunkvrport.archive` from the 0.3.0 release or your local build, and `$out` to a new directory.

```powershell
python tools/monowire/build.py --game "$game" --wolvenkit "$wk" --archive "$base" --output "$out"
if ($LASTEXITCODE -ne 0) { throw "Monowire archive build failed" }
Copy-Item -LiteralPath "$out\cyberpunkvrport.archive" -Destination ".\mods\archive\cyberpunkvrport.archive"
```

The generator unpacks the result and verifies the resources before writing the output.
Only the combined archive ships. `Appearances.csv` lists the variants for review.

Deployment helpers live in `scripts/`:
- `scripts/deploy_plugin.ps1`: DLL + loader iteration deploy (`-GameRoot <path> -BuildDir build\patchday\sdk25-build`) that backs up prior binaries and verifies SHA256 without touching user settings.
- `scripts/deploy_full.ps1` / `scripts/deploy_stereo.ps1`: full package and shader/asset deployment (check each script's `param(...)` block for options).

## Testing, Audits & Performance

- **Rust unit tests**: `cargo test` inside `rust/` (covers 1,000+ pure-Rust unit tests across crates).
- **Standalone suites**: CTest, Python, Lua, and simulator validation suites live under `tools/` (including `tools/quickboot_tests/` for automated save launch and `tools/audit/check_reads.py` for RTTI/script-hook signature audits).
- **Live VR validation**: Use `tools/quickboot_tests/launch_to_save.py` with the OpenXR Simulator (`simxr.py`) and inspect real stereo eye captures (`Sim.shot(..., eyes='both')`). Keep game launch and RenderDoc/Nsight capture replay strictly serialized.
- **Performance**: Always profile with Frame Generation disabled (`xr_framegen=0` and game FrameGen off), and validate bottlenecks using actual GPU/pass timings and frame-time distributions (1% / 0.1% lows, hitch counts) rather than frame-paced averages alone (see `tools/vr_bench/README.md`).
