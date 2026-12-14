//! World UI (street name signs, device screens) sharp at VR distances.
//!
//! In-world UI is rendered into a shared atlas. Each widget gets a slot of 1/64 .. 1/2 of it, picked from its
//! "coverage": projected area / (view width * view height). In VR that view is the port's combined view (~111 degrees
//! vertical), so the same sign at the same distance gets ~10x less coverage than in flat and sits in the smallest slot
//! until the player is almost under it. (Why signs look sharp at the lens edge: the projection stretches there.)
//!
//! Two coverage routines (game 2.5):
//! - street signs, exe+0x608508: `divss xmm1,xmm0; movss [rbx+58h],xmm1` at +0x6085F9 (never reads the component's
//!   screenAreaMultiplier, so that field cannot fix it from script);
//! - device screens (computers, terminals, vending machines), exe+0x606DBC: `mulss xmm4,xmm6` (screenAreaMultiplier);
//!   `comiss xmm4,xmm3` at +0x606EBE, then the engine's own clamp to [0, 1].
//! Each gets coverage = min(coverage * scale, max(coverage, cap)): far widgets get the full boost, but the boost alone
//! never lifts a widget past the cap. The atlas has only 15 big slots; without the cap, mid-size signs boosted into them
//! crowd out the widgets that really fill the view. Screens have their own pair (read up close: higher boost, no cap).
//! Live in config\world_ui_sharp.ini, re-read every second.
use core::sync::atomic::{AtomicBool, Ordering};
use cvr_engine::code::{image_base, read_bytes};
use cvr_engine::trampoline::{allocate, patch_jump, Code};

/// What the stubs read (addresses baked into them at install: never move or copy these).
#[no_mangle]
pub static mut CVR_WorldUiCoverageScale: f32 = 10.0;
const DEFAULT_SCALE: f32 = 10.0;
/// A fraction of the view (the ini takes percent, like the atlas size thresholds 50.57 / 12.64 / 3.1605 / 0.79 / ...).
/// f32::MAX = off. 3.16% is just under the third-biggest size: the 7 biggest slots stay for widgets that really
/// cover that much.
#[no_mangle]
pub static mut CVR_WorldUiCoverageCap: f32 = DEFAULT_CAP_PERCENT / 100.0;
const DEFAULT_CAP_PERCENT: f32 = 3.16;
#[no_mangle]
pub static mut CVR_WorldUiScreenScale: f32 = 20.0;
const DEFAULT_SCREEN_SCALE: f32 = 20.0;
#[no_mangle]
pub static mut CVR_WorldUiScreenCap: f32 = f32::MAX;
static STARTED: AtomicBool = AtomicBool::new(false);

struct Site {
    name: &'static str,
    /// where the jump goes
    rva: usize,
    /// bytes checked from `check_rva` (the patched ones and the context before them)
    check_rva: usize,
    check: &'static [u8],
    /// bytes replaced at `rva`
    replace: usize,
}

const STREET: Site = Site {
    name: "street signs",
    rva: 0x6085F9,
    check_rva: 0x6085EF,
    // movss xmm0,[rdi+10h]; mulss xmm0,[rdi+14h]; divss xmm1,xmm0; movss [rbx+58h],xmm1
    check: b"\xF3\x0F\x10\x47\x10\xF3\x0F\x59\x47\x14\xF3\x0F\x5E\xC8\xF3\x0F\x11\x4B\x58",
    replace: 9,
};
const SCREENS: Site = Site {
    name: "device screens",
    rva: 0x606EBE,
    check_rva: 0x606EB0,
    // movss xmm0,[rdi+14h]; mulss xmm0,[rdi+10h]; divss xmm4,xmm0; mulss xmm4,xmm6; comiss xmm4,xmm3
    check: b"\xF3\x0F\x10\x47\x14\xF3\x0F\x59\x47\x10\xF3\x0F\x5E\xE0\xF3\x0F\x59\xE6\x0F\x2F\xE3",
    replace: 7,
};

fn matches(site: &Site) -> bool {
    let mut got = vec![0u8; site.check.len()];
    read_bytes(image_base() + site.check_rva, &mut got) && got == site.check
}

/// xmmN = min(xmmN * scale, max(xmmN, cap)), with xmm2 as scratch saved on the stack. No flags touched (lea, not
/// sub/add, for rsp), no other register changed. `n` = 1 (street signs) or 4 (device screens).
fn emit_scale(c: &mut Code, n: u8, scale: *const f32, cap: *const f32) {
    c.bytes(&[0x50]); // push rax
    c.bytes(&[0x48, 0x8D, 0x64, 0x24, 0xF0]); // lea rsp,[rsp-10h]
    c.bytes(&[0xF3, 0x0F, 0x7F, 0x14, 0x24]); // movdqu [rsp],xmm2
    c.mov_rax(cap as u64);
    c.bytes(&[0xF3, 0x0F, 0x10, 0x10]); // movss xmm2,[rax]          cap
    c.bytes(&[0xF3, 0x0F, 0x5F, 0xD0 | n]); // maxss xmm2,xmmN       max(cap, coverage)
    c.mov_rax(scale as u64);
    c.bytes(&[0xF3, 0x0F, 0x59, n << 3]); // mulss xmmN,[rax]       coverage * scale
    c.bytes(&[0xF3, 0x0F, 0x5D, 0xC2 | (n << 3)]); // minss xmmN,xmm2
    c.bytes(&[0xF3, 0x0F, 0x6F, 0x14, 0x24]); // movdqu xmm2,[rsp]
    c.bytes(&[0x48, 0x8D, 0x64, 0x24, 0x10]); // lea rsp,[rsp+10h]
    c.bytes(&[0x58]); // pop rax
}

unsafe fn install_site(site: &Site) -> bool {
    if !matches(site) {
        super::env::log(&format!("WorldUiSharp: {} site does not match (different game build?); not patched\n", site.name));
        return false;
    }
    let at = image_base() + site.rva;
    let Some(stub) = allocate(at, 128) else {
        super::env::log("WorldUiSharp: no trampoline memory\n");
        return false;
    };
    let mut c = Code::new(stub);
    if site.rva == STREET.rva {
        c.bytes(&[0xF3, 0x0F, 0x5E, 0xC8]); // divss xmm1,xmm0
        emit_scale(&mut c, 1, &raw const CVR_WorldUiCoverageScale, &raw const CVR_WorldUiCoverageCap); // xmm1
        c.bytes(&[0xF3, 0x0F, 0x11, 0x4B, 0x58]); // movss [rbx+58h],xmm1
    } else {
        c.bytes(&[0xF3, 0x0F, 0x59, 0xE6]); // mulss xmm4,xmm6
        emit_scale(&mut c, 4, &raw const CVR_WorldUiScreenScale, &raw const CVR_WorldUiScreenCap); // xmm4
        c.bytes(&[0x0F, 0x2F, 0xE3]); // comiss xmm4,xmm3 (the flags the native jb reads)
    }
    c.jmp(at + site.replace);
    // SAFETY: fresh arena memory; the site matched byte for byte and the stub reproduces the replaced instructions.
    unsafe {
        c.commit();
        patch_jump(at, site.replace, stub);
    }
    true
}

fn config_path() -> std::path::PathBuf {
    cvr_host::paths::file(cvr_host::paths::Folder::Config, "world_ui_sharp.ini")
}

fn read_key(key: &str) -> Option<f32> {
    let text = std::fs::read_to_string(config_path()).ok()?;
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix(key).map(|r| r.trim_start()).and_then(|r| r.strip_prefix('=')) {
            if let Ok(x) = v.trim().parse::<f32>() {
                if x.is_finite() {
                    return Some(x);
                }
            }
        }
    }
    None
}
/// Percent in the ini; 0 = off. Missing: the default (signs capped, screens not).
fn read_cap(key: &'static str) -> f32 {
    let x = read_key(key).unwrap_or(if key == "cap" { DEFAULT_CAP_PERCENT } else { 0.0 });
    if x > 0.0 { (x / 100.0).clamp(1e-6, 1e6) } else { f32::MAX }
}
/// SAFETY: `p` is one of the CVR_WorldUi* statics; a plain aligned f32 store the stubs read with one instruction.
unsafe fn store(p: *mut f32, x: f32) {
    unsafe { core::ptr::write_volatile(p, x) };
}
/// One live setting: ini key, the static the stubs read, how to parse it, how to log it.
struct Setting {
    key: &'static str,
    at: *mut f32,
    read: fn(&'static str) -> f32,
    last: f32,
}
fn read_scale_key(key: &'static str) -> f32 {
    let d = if key == "scale" { DEFAULT_SCALE } else { DEFAULT_SCREEN_SCALE };
    read_key(key).map_or(d, |x| x.clamp(0.1, 1000.0))
}
fn settings() -> [Setting; 4] {
    [
        Setting { key: "scale", at: &raw mut CVR_WorldUiCoverageScale, read: read_scale_key, last: f32::NAN },
        Setting { key: "cap", at: &raw mut CVR_WorldUiCoverageCap, read: read_cap, last: f32::NAN },
        Setting { key: "screen_scale", at: &raw mut CVR_WorldUiScreenScale, read: read_scale_key, last: f32::NAN },
        Setting { key: "screen_cap", at: &raw mut CVR_WorldUiScreenCap, read: read_cap, last: f32::NAN },
    ]
}
fn apply(all: &mut [Setting], log: bool) {
    for s in all.iter_mut() {
        let v = (s.read)(s.key);
        if v != s.last {
            // SAFETY: s.at is one of the statics above.
            unsafe { store(s.at, v) };
            if log {
                let shown = if v == f32::MAX {
                    "off".to_string()
                } else if s.key.ends_with("cap") {
                    format!("{}%", v * 100.0)
                } else {
                    v.to_string()
                };
                super::env::log(&format!("WorldUiSharp: {} = {shown}\n", s.key));
            }
            s.last = v;
        }
    }
}

fn watch_config() {
    let path = config_path();
    if !path.exists() {
        let _ = std::fs::write(
            &path,
            format!(
                "; World UI sharpness in VR (street signs, device screens). Read live, every second.\n\
                 ; scale: multiplies the on-screen coverage the engine sizes their texture by. 1 = engine default,\n\
                 ; ~10 = about what flat asks for at the same distance.\n\
                 scale={DEFAULT_SCALE}\n\
                 ; cap, percent of the view: the boost alone never lifts a widget past this, so small signs don't\n\
                 ; take the few big atlas slots. 3.16 = just under the 3rd-biggest slot size. 0 = off.\n\
                 cap={DEFAULT_CAP_PERCENT}\n\
                 ; Device screens (computers, terminals, vending machines) have their own pair:\n\
                 screen_scale={DEFAULT_SCREEN_SCALE}\n\
                 screen_cap=0\n"
            ),
        );
    }
    let mut all = settings();
    loop {
        apply(&mut all, true);
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

#[no_mangle]
pub unsafe extern "C" fn cvr_hook_world_ui_sharp_install() -> bool {
    if STARTED.swap(true, Ordering::SeqCst) {
        return true;
    }
    apply(&mut settings(), false);
    // SAFETY: boot stage, before the world UI runs; each site is verified before it is touched.
    let a = unsafe { install_site(&STREET) };
    let b = unsafe { install_site(&SCREENS) };
    let yn = |x: bool| if x { "patched" } else { "NOT patched" };
    super::env::log(&format!("WorldUiSharp: street signs {}, device screens {}\n", yn(a), yn(b)));
    let _ = std::thread::Builder::new().name("cvr-world-ui-sharp".into()).spawn(watch_config);
    a || b
}
