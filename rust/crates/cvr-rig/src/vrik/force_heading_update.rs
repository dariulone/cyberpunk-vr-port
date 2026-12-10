//! ForceHeadingUpdate (formerly src/Hooks/ForceHeadingUpdate.cpp): a pure byte patch, nothing of ours runs at the site.
//! It forces the engine to recompute the heading every frame rather than only when its own input says so: the call's
//! result is discarded and `al` cleared, so the caller always takes the recompute branch.
use super::env::log;
use cvr_engine::code::find_pattern;
use cvr_engine::trampoline::{allocate, patch_jump, Code};

/// 2.51 (sub_14092CDD0 @ 0x92D621): movaps xmm1,xmm12 / call <rel32> / movaps xmm15,[rsp+120h] / test al,al / jnz
const PATTERN: &[u8] = b"\x41\x0F\x28\xCC\xE8\x00\x00\x00\x00\x44\x0F\x28\xBC\x24\x20\x01\x00\x00\x84\xC0\x75";
const MASK: &[u8] = b"xxxxx????xxxxxxxxxxxx";
const REPLACE: usize = 20;

/// The stub at `at`: movaps xmm1,xmm12, the call through rax to `call_target`, xmm15 reload, xor al,al, and back past the site.
pub fn stub(at: usize, site: usize, call_target: u64) -> Code {
    let mut c = Code::new(at);
    c.bytes(&[0x41, 0x0F, 0x28, 0xCC]) // movaps xmm1,xmm12
        .mov_rax(call_target)
        .bytes(&[0xFF, 0xD0]) // call rax
        .bytes(&[0x44, 0x0F, 0x28, 0xBC, 0x24, 0x20, 0x01, 0x00, 0x00]) // movaps xmm15,[rsp+120h]
        .bytes(&[0x30, 0xC0]) // xor al,al
        .jmp(site + REPLACE);
    c
}

/// Installed from src/Hooks/ForceHeadingUpdate.cpp's registration (Boot, 75).
#[no_mangle]
pub unsafe extern "C" fn cvr_hook_force_heading_update_install() -> bool {
    let Some(found) = find_pattern("Cyberpunk2077.exe", PATTERN, MASK) else { return false };
    let Some(tramp) = allocate(found, 256) else { return false };
    let rel_call = core::ptr::read_unaligned((found + 5) as *const i32);
    let call_target = (found as i64 + 9 + rel_call as i64) as u64;
    let code = stub(tramp, found, call_target);
    code.commit();
    patch_jump(found, REPLACE, tramp);
    log(&format!("ForceHeadingUpdate hook installed at {:016X} target={:016X}\n", found, call_target));
    true
}