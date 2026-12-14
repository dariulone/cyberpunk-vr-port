//! World UI (street name signs, device screens) sharp at VR distances.
//!
//! In-world UI is rendered into a shared atlas. Each widget gets a square slot of 1/64 .. 1/2 of it, picked from its
//! "coverage": projected area / (view width * view height). In VR the view the engine measures against is the port's
//! combined 6128x3080 view at ~111 degrees vertical, so the same sign at the same distance gets ~10x less coverage than
//! in flat (16:9 at ~51 degrees vertical) and stays in the smallest slot (a few dozen pixels for a whole sign) until the
//! player is almost under it. That is also why signs look sharp at the edge of the lens: the projection stretches
//! there, coverage goes up. Resolution does not matter (coverage is a ratio).
//!
//! Two coverage routines (game 2.5, exe+...):
//! - street signs, 0x608508: `divss xmm1,xmm0; movss [rbx+58h],xmm1` at 0x6085F9. It never reads the component's
//!   screenAreaMultiplier, so that field cannot be used from script for these.
//! - device screens (computers, terminals, vending machines), 0x606DBC: `mulss xmm4,xmm6` (screenAreaMultiplier);
//!   `comiss xmm4,xmm3` at 0x606EBE, followed by the engine's own clamp to [0, 1].
//! Both results are multiplied by SCALE. 10 brings VR back to what flat asks for at the same distance.
use core::sync::atomic::{AtomicBool, Ordering};
use cvr_engine::code::{image_base, read_bytes};
use cvr_engine::trampoline::{allocate, patch_jump, Code};

/// The multiplier the stubs read (its address is baked into them).
#[no_mangle]
pub static mut CVR_WorldUiCoverageScale: f32 = 10.0;
static STARTED: AtomicBool = AtomicBool::new(false);

struct Site {
    name: &'static str,
    /// where the jump goes
    rva: usize,
    /// bytes checked from `check_rva` (the replaced ones and the context before them)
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

/// push rax; mov rax,&SCALE; mulss xmmN,[rax]; pop rax  (no flags touched)
fn emit_scale(c: &mut Code, modrm: u8) {
    c.bytes(&[0x50]).mov_rax((&raw const CVR_WorldUiCoverageScale) as u64).bytes(&[0xF3, 0x0F, 0x59, modrm]).bytes(&[0x58]);
}

unsafe fn install_site(site: &Site) -> bool {
    if !matches(site) {
        super::env::log(&format!("WorldUiSharp: {} site does not match (different game build?); not patched\n", site.name));
        return false;
    }
    let at = image_base() + site.rva;
    let Some(stub) = allocate(at, 64) else {
        super::env::log("WorldUiSharp: no trampoline memory\n");
        return false;
    };
    let mut c = Code::new(stub);
    if site.rva == STREET.rva {
        c.bytes(&[0xF3, 0x0F, 0x5E, 0xC8]); // divss xmm1,xmm0
        emit_scale(&mut c, 0x08); // mulss xmm1,[rax]
        c.bytes(&[0xF3, 0x0F, 0x11, 0x4B, 0x58]); // movss [rbx+58h],xmm1
    } else {
        c.bytes(&[0xF3, 0x0F, 0x59, 0xE6]); // mulss xmm4,xmm6
        emit_scale(&mut c, 0x20); // mulss xmm4,[rax]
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

#[no_mangle]
pub unsafe extern "C" fn cvr_hook_world_ui_sharp_install() -> bool {
    if STARTED.swap(true, Ordering::SeqCst) {
        return true;
    }
    // SAFETY: boot stage, before the world UI runs; each site is verified before it is touched.
    let a = unsafe { install_site(&STREET) };
    let b = unsafe { install_site(&SCREENS) };
    let yn = |x: bool| if x { "patched" } else { "NOT patched" };
    super::env::log(&format!("WorldUiSharp: street signs {}, device screens {}\n", yn(a), yn(b)));
    a || b
}
