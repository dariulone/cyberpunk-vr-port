# Building the Monowire assets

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
