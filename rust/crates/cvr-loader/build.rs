//! The proxy's exports: every function of the system's xinput9_1_0.dll (exports.txt, read from Windows 11's: the name
//! and the system DLL's ordinal), each a jump through the table the DLL fills from the real one. Writes the linker's
//! .def and the stubs' assembly. XInput is a DLL overlays and input remappers inline-hook, so each stub suits a hook:
//! 16 bytes of its own (a 14-byte patch on one export cannot reach into the next), and no RIP-relative operand (the
//! table's absolute address in rax, volatile and no argument in the x64 ABI, then a jump through it), so a hook that
//! copies the first instructions into its trampoline as they are still lands in the real function.
use std::fmt::Write as _;

/// The DLL this crate stands in for (its file name without .dll; [lib] name in Cargo.toml is the same).
const PROXY: &str = "xinput9_1_0";

fn main() {
    let dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let list = std::fs::read_to_string(dir.join("exports.txt")).unwrap();
    let mut def = format!("LIBRARY {PROXY}\r\nEXPORTS\r\n");
    let mut asm = String::new();
    let mut table = String::from("pub const NAMES: &[&str] = &[\n");
    let mut count = 0usize;
    for line in list.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (name, ordinal) = match line.split_once(char::is_whitespace) {
            Some((n, o)) => (n, Some(o.trim().trim_start_matches('@').parse::<u16>().expect("an export's ordinal"))),
            None => (line, None),
        };
        assert!(name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'), "an export name: {name}");
        match ordinal {
            Some(o) => {
                let _ = write!(def, "    {name} @{o}\r\n");
            }
            None => {
                let _ = write!(def, "    {name}\r\n");
            }
        }
        let _ = write!(
            asm,
            ".p2align 4, 0xCC\n.globl {name}\n{name}:\n    movabs rax, offset {{real}}\n    jmp qword ptr [rax + {}]\n",
            count * 8
        );
        let _ = writeln!(table, "    \"{name}\",");
        count += 1;
    }
    table.push_str("];\n");
    let _ = write!(
        table,
        "pub const COUNT: usize = {count};\npub const PROXY: &str = \"{PROXY}\";\ncore::arch::global_asm!(\".text\\n{}\", real = sym crate::REAL);\n",
        asm.replace('\n', "\\n")
    );
    std::fs::write(out.join("proxy.def"), def).unwrap();
    std::fs::write(out.join("stubs.rs"), table).unwrap();
    println!("cargo:rustc-cdylib-link-arg=/DEF:{}", out.join("proxy.def").display());
    println!("cargo:rerun-if-changed=exports.txt");
    println!("cargo:rerun-if-changed=build.rs");
}
