//! The world markers' vertex shaders for the Rust build (world_marker_shader.rs embeds them): src/Render/WorldMarkers.hlsl
//! compiled by DXC exactly as cmake/EmbedWorldMarkerShaders.cmake compiles it for the reference build (`-T vs_6_0 -E
//! <variant>Main -O3`), with the compiler CMake found (CVR_DXC, which cmake/RustStaticlib.cmake passes) or else the
//! newest Windows SDK's. Only the rust-build feature needs them; other builds of the crate skip the step.
use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::Command;

/// The variants in the table's order (world_marker_shader.rs `plugin::TABLE`).
const VARIANTS: [&str; 6] = ["Sprite", "Procedural", "SpriteStereo", "TextStereo", "SpriteStereoZ", "SpriteStereoOne"];

fn dxc() -> PathBuf {
    if let Some(path) = std::env::var_os("CVR_DXC") {
        return path.into();
    }
    let root = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut found: Vec<PathBuf> = std::fs::read_dir(&root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path().join("x64").join("dxc.exe"))
        .filter(|path| path.is_file())
        .collect();
    found.sort();
    found.pop().expect("dxc.exe: set CVR_DXC or install the Windows SDK")
}

/// Virtual geometry's shaders of virtual_geometry/groups, for the tests too.
fn group_shaders() {
    for name in ["vg_group_args", "vg_group_proof", "vg_group_cut", "vg_group_cut_copy", "vg_group_depths"] {
        let source = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join(format!("../../shaders/hlsl/{name}.hlsl"));
        println!("cargo:rerun-if-changed={}", source.display());
        let binary = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join(format!("{name}.dxil"));
        let output = Command::new(dxc()).args(["-T", "cs_6_0", "-E", "main", "-O3", "-WX", "-Fo"]).arg(&binary).arg(&source).output().expect("dxc could not be started");
        assert!(output.status.success(), "{name}.hlsl: {}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }
    let source = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../shaders/hlsl/vg_group_args.hlsl");
    for of in ["looks", "cells"] {
        let binary = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join(format!("vg_group_{of}.dxil"));
        let output = Command::new(dxc()).args(["-T", "cs_6_0", "-E", "main", "-D", &of.to_uppercase(), "-O3", "-WX", "-Fo"]).arg(&binary).arg(&source).output().expect("dxc could not be started");
        assert!(output.status.success(), "vg_group_args.hlsl, {of}: {}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }
    let source = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../shaders/hlsl/vg_giant.hlsl");
    println!("cargo:rerun-if-changed={}", source.display());
    for entry in ["turn", "nodes", "groups", "clusters", "draws", "place", "decode"] {
        let binary = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join(format!("vg_giant_{entry}.dxil"));
        let output = Command::new(dxc()).args(["-T", "cs_6_0", "-E", entry, "-D", "LIVE", "-O3", "-WX", "-Fo"]).arg(&binary).arg(&source).output().expect("dxc could not be started");
        assert!(output.status.success(), "vg_giant.hlsl, {entry}: {}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }
}

/// What builds the levels and trees (virtual_geometry/lod/cache.rs): whatever of it changes, nothing it made before is used.
fn builder() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../..");
    let mut files: Vec<PathBuf> = ["src/vg_hierarchy.cpp", "src/vg_lod_chain.cpp", "src/vg_chunk.hpp", "include/vg_hierarchy.h", "include/vg_lod_chain.h"].iter().map(|f| root.join("tools/virtual_geometry").join(f)).collect();
    let library = root.join("externals/meshoptimizer/src");
    files.extend(std::fs::read_dir(&library).expect("meshoptimizer").map(|f| f.unwrap().path()));
    files.sort();
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    for f in files {
        println!("cargo:rerun-if-changed={}", f.display());
        // (the same with either kind of line ends)
        for b in std::fs::read(&f).unwrap_or_else(|e| panic!("{}: {e}", f.display())).into_iter().filter(|b| *b != b'\r') {
            hash = (hash ^ u64::from(b)).wrapping_mul(0x100_0000_01B3);
        }
    }
    println!("cargo:rustc-env=CVR_VG_BUILDER={hash:016x}");
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    builder();
    println!("cargo:rerun-if-env-changed=CVR_DXC");
    group_shaders();
    if std::env::var_os("CARGO_FEATURE_RUST_BUILD").is_none() {
        return;
    }
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let source = manifest.join("..").join("..").join("..").join("src").join("Render").join("WorldMarkers.hlsl");
    println!("cargo:rerun-if-changed={}", source.display());
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let dxc = dxc();
    let mut table = String::from(
        "// Generated by build.rs: the world markers' DXIL, 16-byte aligned as the reference build's arrays.\n\
         #[repr(C, align(16))]\npub struct Aligned<const N: usize>(pub [u8; N]);\n",
    );
    for variant in VARIANTS {
        let binary = out.join(format!("{variant}.dxil"));
        let output = Command::new(&dxc)
            .args(["-T", "vs_6_0", "-E", &format!("{variant}Main"), "-O3", "-Fo"])
            .arg(&binary)
            .arg(&source)
            .output()
            .expect("dxc could not be started");
        assert!(
            output.status.success(),
            "World marker {variant} shader failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let size = std::fs::metadata(&binary).unwrap().len();
        writeln!(
            table,
            "pub static {}: Aligned<{size}> = Aligned(*include_bytes!({:?}));",
            variant.to_uppercase(),
            binary.display().to_string()
        )
        .unwrap();
    }
    std::fs::write(out.join("world_marker_dxil.rs"), table).unwrap();
}
