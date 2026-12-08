//! One invocation of the branch the engine skips while Streaming/ForceUnstream is true.
use core::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use cvr_engine::{code, hooks};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;

const TIMEOUT_MS: u64 = 250;
const FORCE_UNSTREAM_VAR_RVA: usize = 0x39160B8;
const BOOL_VTABLE_RVA: usize = 0x3078FA0;
const OPTION_VALUE: usize = 0x30;
const FORCE_UNSTREAM_BRANCH_RVA: usize = 0x2A8512;
const STREAM_SELECTION_RVA: usize = 0x51B8D4;
const CHAIN: &str = "streaming-menu-cleanup";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Entrance {
    NativeMenu,
    NativeMap,
    VrMap,
}

const ENTRANCES: [Entrance; 3] = [Entrance::NativeMenu, Entrance::NativeMap, Entrance::VrMap];

impl Entrance {
    fn index(self) -> usize {
        match self {
            Self::NativeMenu => 0,
            Self::NativeMap => 1,
            Self::VrMap => 2,
        }
    }
}

struct Requests([AtomicU64; 3]);

impl Requests {
    const fn new() -> Self {
        Self([const { AtomicU64::new(0) }; 3])
    }

    fn arm(&self, entrance: Entrance, now: u64) {
        self.0[entrance.index()].store(now.saturating_add(TIMEOUT_MS), Ordering::Release);
    }

    fn cancel(&self, entrance: Entrance) -> bool {
        self.0[entrance.index()].swap(0, Ordering::AcqRel) != 0
    }

    fn next(&self) -> Option<(Entrance, u64)> {
        ENTRANCES.into_iter().filter_map(|entrance| {
            let at = self.0[entrance.index()].load(Ordering::Acquire);
            (at != 0).then_some((entrance, at))
        }).min_by_key(|&(_, at)| at)
    }

    fn clear(&self, entrance: Entrance, at: u64) -> bool {
        self.0[entrance.index()].compare_exchange(at, 0, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

static REQUESTS: Requests = Requests::new();
static OPTION: OnceLock<usize> = OnceLock::new();
type Select = unsafe extern "C" fn(usize, usize, usize);
static mut ORIGINAL: *mut c_void = core::ptr::null_mut();

fn now() -> u64 {
    // SAFETY: monotonic Windows clock.
    unsafe { GetTickCount64() }
}

fn matches_name(address: usize, expected: &[u8]) -> bool {
    let Some(pointer) = code::peek::<usize>(address) else { return false };
    let mut name = [0; 16];
    code::read_bytes(pointer, &mut name[..expected.len()]) && &name[..expected.len()] == expected
}

pub fn install() {
    let base = code::image_base();
    let option = base + FORCE_UNSTREAM_VAR_RVA;
    let valid_option = code::peek::<usize>(option) == Some(base + BOOL_VTABLE_RVA)
        && matches_name(option + 8, b"ForceUnstream\0")
        && matches_name(option + 16, b"Streaming\0");
    let branch = code::Pattern::parse("44 38 25 CF DB 66 03 75 0E 4D 8B C7 49 8B D6 48 8B CF E8 AB 33 27 00")
        .is_some_and(|pattern| code::expect(base + FORCE_UNSTREAM_BRANCH_RVA, &pattern));
    if !valid_option || !branch {
        cvr_host::log!("[streaming-cleanup] engine option or its reader does not match\n");
        return;
    }
    // SAFETY: the checked branch calls this routine with three pointer-sized arguments.
    let installed = unsafe {
        hooks::install_chain(CHAIN, &[hooks::Detour {
            name: "Streaming.Select", target: STREAM_SELECTION_RVA, absolute: false,
            detour: select as *const _, original: &raw mut ORIGINAL,
            expect: Some("48 8B C4 48 89 58 08 48 89 70 10 48 89 78 20 55 41 56 41 57"),
        }])
    }.is_ok();
    if installed {
        let _ = OPTION.set(option + OPTION_VALUE);
    }
}

pub fn opened(entrance: Entrance) {
    if cvr_settings::streaming_cleanup_enabled()
        && OPTION.get().and_then(|&at| code::peek::<u8>(at)) == Some(0)
    {
        REQUESTS.arm(entrance, now());
    }
}

pub fn closed(entrance: Entrance) {
    REQUESTS.cancel(entrance);
}

pub fn cancel_all() {
    for entrance in ENTRANCES {
        REQUESTS.cancel(entrance);
    }
}

pub fn tick() {
    if let Some((entrance, at)) = REQUESTS.next() {
        if at <= now() {
            REQUESTS.clear(entrance, at);
        }
    }
}

pub fn uninstall() {
    cancel_all();
    hooks::uninstall_chain(CHAIN);
}

unsafe extern "C" fn select(streamer: usize, jobs: usize, view: usize) {
    if cvr_settings::streaming_cleanup_enabled() {
        if let Some((entrance, at)) = REQUESTS.next() {
            if REQUESTS.clear(entrance, at) {
                if at > now() && cvr_settings::streaming_cleanup_enabled() {
                    // The only native caller reaches us when ForceUnstream is false. Its true
                    // branch skips this void call and continues processing the same streaming pass.
                    return;
                }
            }
        }
    }
    // SAFETY: the installed trampoline expects the caller's original arguments.
    unsafe { core::mem::transmute::<_, Select>(ORIGINAL)(streamer, jobs, view) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_pass_per_request_and_distinct_menu_and_map_requests() {
        let requests = Requests::new();
        requests.arm(Entrance::NativeMenu, 100);
        requests.arm(Entrance::NativeMap, 110);
        assert_eq!(requests.next(), Some((Entrance::NativeMenu, 350)));
        assert!(requests.clear(Entrance::NativeMenu, 350));
        assert!(!requests.clear(Entrance::NativeMenu, 350));
        assert_eq!(requests.next(), Some((Entrance::NativeMap, 360)));
        assert!(requests.cancel(Entrance::NativeMap));
        assert!(requests.next().is_none());
    }

    #[test]
    fn a_stale_pass_cannot_clear_a_newer_request() {
        let requests = Requests::new();
        requests.arm(Entrance::VrMap, 100);
        let (entrance, deadline) = requests.next().unwrap();
        requests.arm(Entrance::VrMap, 101);
        assert!(!requests.clear(entrance, deadline));
        assert_eq!(requests.next(), Some((Entrance::VrMap, 351)));
    }
}
