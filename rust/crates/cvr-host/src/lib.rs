//! Services every Rust DLL of the port needs before it does anything game-specific: where its folders are
//! (`paths`, formerly src/Core/Paths.cpp), the log (`log`, src/Core/Log.cpp's `Log`), a guard that keeps a Rust
//! panic from unwinding into the engine (`guard`), and the script compiler hand-off (`scripts`,
//! src/Core/ScriptCompiler.cpp), and the launcher's DEBUG gate over the diagnostic flags (`debug_gate`,
//! src/Utils/DebugGate.cpp), and the probe's internal-command flag the D3D12 hooks honour (`probe`,
//! include/Render/RenderProbeScope.hpp).
/// The release this build is (the package's version; Cargo's own stays three-part semver).
pub const RELEASE: &str = "0.3.3.5";

pub mod debug_gate;
pub mod fast;
pub mod guard;
pub mod hitch;
pub mod log;
pub mod paths;
pub mod probe;
pub mod rifle_elbow;
pub mod scripts;
pub mod snap_turn;
pub mod submission;
pub mod wide;

/// The calling thread named for debuggers and profilers (main's c41b2e23d: the VR worker threads named).
pub fn name_this_thread(name: &str) {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: the current thread's pseudo handle and a NUL-terminated name alive for the call.
    unsafe {
        windows_sys::Win32::System::Threading::SetThreadDescription(windows_sys::Win32::System::Threading::GetCurrentThread(), wide.as_ptr());
    }
}

/// Converts QPC ticks at `freq` Hz to microseconds without the signed 10.675-day overflow of `t * 1_000_000 / f`.
pub fn qpc_to_us(ticks: i64, freq: i64) -> u64 {
    if ticks <= 0 || freq <= 0 {
        return 0;
    }
    let t = ticks as u64;
    let f = freq as u64;
    let whole = (t / f).saturating_mul(1_000_000);
    let rem = t % f;
    let frac = if let Some(scaled) = rem.checked_mul(1_000_000) {
        scaled / f
    } else {
        ((rem as u128 * 1_000_000) / f as u128) as u64
    };
    whole.saturating_add(frac)
}

/// Current QPC timestamp in microseconds (overflow-free `XrDiagNowUs`).
pub fn qpc_now_us() -> u64 {
    use std::sync::OnceLock;
    use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    static FREQ: OnceLock<i64> = OnceLock::new();
    let freq = *FREQ.get_or_init(|| {
        let mut f = 0i64;
        // SAFETY: plain out-parameter.
        unsafe { QueryPerformanceFrequency(&mut f) };
        f
    });
    if freq <= 0 {
        return 0;
    }
    let mut t = 0i64;
    // SAFETY: plain out-parameter.
    unsafe { QueryPerformanceCounter(&mut t) };
    qpc_to_us(t, freq)
}

#[cfg(test)]
mod qpc_tests {
    use super::{qpc_now_us, qpc_to_us};

    #[test]
    fn qpc_to_us_handles_bounds_and_post_overflow_uptime() {
        let f = 10_000_000i64;
        assert_eq!(qpc_to_us(0, f), 0);
        assert_eq!(qpc_to_us(-100, f), 0);
        assert_eq!(qpc_to_us(100, 0), 0);
        assert_eq!(qpc_to_us(100, -1), 0);
        for t in [0, 1, 9, 10, 9_999_999, 123_456_789_012, 9_223_372_036_854] {
            assert_eq!(qpc_to_us(t, f), (t * 1_000_000 / f) as u64);
        }
        // Past 10.675 days at 10 MHz (i64::MAX / 1_000_000 = 9_223_372_036_854).
        assert_eq!(qpc_to_us(10_357_602_592_646, f), 1_035_760_259_264);
        assert_eq!(qpc_to_us(14_595_460_000_000, f), 1_459_546_000_000);
        assert_eq!(qpc_to_us(86_400_000_000_000, f), 8_640_000_000_000);
        assert!(qpc_to_us(9_223_372_036_860, f) > qpc_to_us(9_223_372_036_850, f));
        // Synthetic huge frequency forcing u128 remainder scaling fallback.
        assert_eq!(qpc_to_us(i64::MAX - 1, i64::MAX), 999_999);
    }

    #[test]
    fn qpc_now_us_is_positive_and_monotonic() {
        let a = qpc_now_us();
        let b = qpc_now_us();
        assert!(a > 0 && b >= a, "a={a} b={b}");
    }
}
