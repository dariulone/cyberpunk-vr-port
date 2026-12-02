//! THE GAME ON THE 3D V-CACHE DIE (2026-12-02): on a Ryzen whose core complexes carry L3 caches of different sizes
//! (7900X3D, 7950X3D, 9900X3D, 9950X3D: one die with the stacked 64 MB, one without), the whole game process is pinned
//! to the logical processors that share the largest L3, once, at the plugin's Main(Load) (plugin.rs, past the returns
//! where the port steps aside) -- still inside WinMain, before the engine makes its job threads, so its worker pool is
//! created on those cores (SetProcessAffinityMask also moves the threads that already exist).
//!
//! WHY THE PORT DOES IT: AMD's V-Cache driver (amd3dvcache) parks the frequency die only while Windows Game Mode sees
//! the game as the foreground app. A VR session does not give it that -- Virtual Desktop's or SteamVR's streamer owns
//! the foreground, the game's window sits behind it -- so the scheduler spreads the game over both dies and its busiest
//! threads land on the die without the cache. Measured on a 7950X3D + RX 7900 XTX in a Quest 3 (Virtual Desktop):
//! cores 16-31 (the frequency die) at 82-84 % carrying the game's hottest threads; pinning the running game to cores
//! 0-15 (mask 0xFFFF, L3 96 MB vs 32 MB) raised the real frame rate from ~35 to 35-40. That measure pinned an already
//! running game from outside (tools/vr_bench/live_monitor.py's pin); here the pin comes before the engine sizes its
//! worker pool, which then sees the narrowed affinity -- not yet measured live.
//!
//! WHEN IT DOES NOTHING (the log says which, except for the first case, where it is never called):
//!   - the port steps aside at Load: another copy installed, Desktop chosen in the launcher, a game build the port
//!     does not know. The game then runs as it is, affinity included (a flat session has Game Mode's foreground);
//!   - more than one processor group (only group 0's caches are read; a process spanning groups has no single mask);
//!   - the process affinity already differs from the system's (the player, a launcher or Process Lasso narrowed it:
//!     their choice stands);
//!   - fewer than two L3 caches, or all of the same size (a single-die CPU, a 7950X, any Intel);
//!   - `xr_vcache_affinity=0` in <port>\config\vrport.ini (read straight from the file here: the live controls
//!     are not polled yet at Load; by then migrate_legacy_layout has moved an earlier release's ini into config). A
//!     missing key or file means 1, on. The value read is kept in cvr_settings::VCACHE_AFFINITY, which the overlay's
//!     whole-file save writes back (cvr-render live_controls_ui.rs) and the first launch's defaults name
//!     (runtime_paths.rs), so the off switch survives an overlay change.
//!
//! The detection is live_monitor.py's vcache_mask(), tested there on the 7950X3D: GetLogicalProcessorInformationEx
//! (RelationCache), each record read by its byte offsets (CACHE_RELATIONSHIP: Level @8, CacheSize @12, GroupMask.Mask
//! @40, GroupMask.Group @48 from the record's start), the L3 records of group 0 compared by size.
use cvr_host::log;

/// The ini key; 0 turns the pin off.
const KEY: &str = "xr_vcache_affinity";

/// What the detection found, for the one log line.
#[derive(Debug, PartialEq, Eq)]
pub struct Pick {
    /// The logical processors sharing the largest L3 (every such cache's, should there be more than one).
    pub mask: u64,
    pub big_mb: u32,
    pub small_mb: u32,
}

/// The L3 caches of processor group 0 in a RelationCache buffer: (size in bytes, processor mask) each. A record whose
/// length is 0 or runs past the buffer ends the walk (a malformed buffer reads as fewer caches, never out of bounds).
pub fn l3_caches(buf: &[u8]) -> Vec<(u32, u64)> {
    const RELATION_CACHE: u32 = 2;
    let u16_at = |at: usize| u16::from_le_bytes([buf[at], buf[at + 1]]);
    let u32_at = |at: usize| u32::from_le_bytes(buf[at..at + 4].try_into().unwrap());
    let u64_at = |at: usize| u64::from_le_bytes(buf[at..at + 8].try_into().unwrap());
    let mut caches = Vec::new();
    let mut at = 0usize;
    while at + 8 <= buf.len() {
        let (relation, length) = (u32_at(at), u32_at(at + 4) as usize);
        if length == 0 || at + length > buf.len() {
            break;
        }
        // The fields read below end at +50 (Group); a shorter cache record is skipped.
        if relation == RELATION_CACHE && length >= 50 && buf[at + 8] == 3 && u16_at(at + 48) == 0 {
            caches.push((u32_at(at + 12), u64_at(at + 40)));
        }
        at += length;
    }
    caches
}

/// The mask to pin to, given group 0's L3 caches and the system's affinity: the processors of the largest L3 when the
/// sizes differ, limited to the system's processors. None when there is nothing to choose (one cache, uniform sizes)
/// or the choice would change nothing (empty, or every processor).
pub fn pick(caches: &[(u32, u64)], system_mask: u64) -> Option<Pick> {
    let big = caches.iter().map(|c| c.0).max()?;
    let small = caches.iter().map(|c| c.0).min()?;
    if caches.len() < 2 || big == small {
        return None;
    }
    let mask = caches.iter().filter(|c| c.0 == big).fold(0u64, |m, c| m | c.1) & system_mask;
    if mask == 0 || mask == system_mask {
        return None;
    }
    Some(Pick { mask, big_mb: big >> 20, small_mb: small >> 20 })
}

/// The key's value in vrport.ini's text: `xr_vcache_affinity=N` or `xr_vcache_affinity = N` (both spellings the live
/// controls' scan accepts), the last such line winning, as the live controls read the file top to bottom. A line whose
/// value is not a number is ignored, as their sscanf ignores it.
pub fn ini_value(text: &str) -> Option<i32> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut value = None;
    for line in text.lines() {
        let Some(rest) = line.trim_start().strip_prefix(KEY) else { continue };
        let Some(rest) = rest.trim_start().strip_prefix('=') else { continue };
        let rest = rest.trim_start();
        let end = rest.char_indices().find(|&(i, ch)| !(ch.is_ascii_digit() || (i == 0 && (ch == '-' || ch == '+')))).map_or(rest.len(), |(i, _)| i);
        if let Ok(v) = rest[..end].parse::<i32>() {
            value = Some(v);
        }
    }
    value
}

/// GetLogicalProcessorInformationEx(RelationCache) into a u64-aligned buffer, as bytes.
fn cache_records() -> Option<Vec<u8>> {
    use windows_sys::Win32::System::SystemInformation::{GetLogicalProcessorInformationEx, RelationCache};
    let mut len = 0u32;
    // SAFETY: a size query (null buffer); the call only writes `len`.
    unsafe { GetLogicalProcessorInformationEx(RelationCache, core::ptr::null_mut(), &mut len) };
    if len == 0 {
        return None;
    }
    let mut words = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `words` holds at least `len` bytes, 8-aligned (the records' widest field is a u64).
    if unsafe { GetLogicalProcessorInformationEx(RelationCache, words.as_mut_ptr().cast(), &mut len) } == 0 {
        return None;
    }
    let len = (len as usize).min(words.len() * 8);
    // SAFETY: `words` is `words.len() * 8` initialised bytes; `len` is within it.
    Some(unsafe { core::slice::from_raw_parts(words.as_ptr().cast::<u8>(), len) }.to_vec())
}

/// At the plugin's Main(Load), on the game's main thread in WinMain, once the port has decided to run: the pin, or the
/// reason there is none, in one log line. Never fails the load.
pub fn apply_at_load() {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::Threading::{GetActiveProcessorGroupCount, GetCurrentProcess, GetProcessAffinityMask, SetProcessAffinityMask};
    let ini = cvr_host::paths::file(cvr_host::paths::Folder::Config, "vrport.ini");
    let value = std::fs::read(&ini).ok().and_then(|b| ini_value(&String::from_utf8_lossy(&b))).unwrap_or(1);
    // Kept for the overlay's whole-file save, which writes the key back from here (VCACHE_AFFINITY's comment).
    cvr_settings::VCACHE_AFFINITY.store(value, core::sync::atomic::Ordering::Relaxed);
    if value == 0 {
        log!("[vcache] disabled by ini ({KEY}=0): affinity left alone\n");
        return;
    }
    // SAFETY: a plain query.
    let groups = unsafe { GetActiveProcessorGroupCount() };
    if groups > 1 {
        log!("[vcache] not applicable: {groups} processor groups\n");
        return;
    }
    let (mut process, mut system) = (0usize, 0usize);
    // SAFETY: the current process's pseudo handle; two out-pointers to locals.
    if unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) } == 0 {
        // SAFETY: a plain query.
        log!("[vcache] not applicable: GetProcessAffinityMask failed ({})\n", unsafe { GetLastError() });
        return;
    }
    if process != system {
        log!("[vcache] not applicable: the affinity was already narrowed ({process:#x} of {system:#x}): left as set\n");
        return;
    }
    let caches = cache_records().map(|b| l3_caches(&b)).unwrap_or_default();
    let Some(p) = pick(&caches, system as u64) else {
        log!("[vcache] not applicable: no larger-L3 core complex ({} L3 caches in group 0)\n", caches.len());
        return;
    };
    // SAFETY: the current process's pseudo handle; a mask within the system's (pick limits it).
    if unsafe { SetProcessAffinityMask(GetCurrentProcess(), p.mask as usize) } == 0 {
        // SAFETY: a plain query.
        log!("[vcache] pinning to mask {:#x} failed ({}): affinity left alone\n", p.mask, unsafe { GetLastError() });
        return;
    }
    log!("[vcache] pinned to mask {:#x} (L3 {} MB vs {} MB; system {system:#x})\n", p.mask, p.big_mb, p.small_mb);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One RelationCache record as Windows lays it out: CACHE_RELATIONSHIP with one GROUP_AFFINITY, 56 bytes in all
    /// (GroupCount 1 at +38, the mask at +40, the group at +48).
    fn record(level: u8, size: u32, mask: u64, group: u16) -> Vec<u8> {
        let mut r = vec![0u8; 56];
        r[0..4].copy_from_slice(&2u32.to_le_bytes());
        r[4..8].copy_from_slice(&56u32.to_le_bytes());
        r[8] = level;
        r[12..16].copy_from_slice(&size.to_le_bytes());
        r[38..40].copy_from_slice(&1u16.to_le_bytes());
        r[40..48].copy_from_slice(&mask.to_le_bytes());
        r[48..50].copy_from_slice(&group.to_le_bytes());
        r
    }
    const MB: u32 = 1 << 20;

    #[test]
    fn v_cache_pair_picks_the_big_die() {
        let mut buf = Vec::new();
        for core in 0..32u64 {
            buf.extend(record(2, MB, 1 << core, 0));
        }
        buf.extend(record(3, 96 * MB, 0xFFFF, 0));
        buf.extend(record(3, 32 * MB, 0xFFFF_0000, 0));
        let caches = l3_caches(&buf);
        assert_eq!(caches, vec![(96 * MB, 0xFFFF), (32 * MB, 0xFFFF_0000)]);
        assert_eq!(pick(&caches, 0xFFFF_FFFF), Some(Pick { mask: 0xFFFF, big_mb: 96, small_mb: 32 }));
    }

    #[test]
    fn uniform_or_single_die_picks_nothing() {
        let uniform = [record(3, 32 * MB, 0xFFFF, 0), record(3, 32 * MB, 0xFFFF_0000, 0)].concat();
        assert_eq!(pick(&l3_caches(&uniform), 0xFFFF_FFFF), None);
        let single = record(3, 96 * MB, 0xFFFF, 0);
        assert_eq!(pick(&l3_caches(&single), 0xFFFF), None);
        assert_eq!(pick(&[], 0xFFFF), None);
    }

    #[test]
    fn other_groups_and_malformed_records_are_skipped() {
        let mut buf = [record(3, 96 * MB, 0xFFFF, 1), record(3, 32 * MB, 0xFFFF_0000, 0)].concat();
        assert_eq!(l3_caches(&buf), vec![(32 * MB, 0xFFFF_0000)]);
        buf.extend(record(3, 96 * MB, 0xFFFF, 0));
        let last = buf.len() - 56;
        buf[last + 4..last + 8].copy_from_slice(&0u32.to_le_bytes()); // length 0 ends the walk
        assert_eq!(l3_caches(&buf), vec![(32 * MB, 0xFFFF_0000)]);
        assert_eq!(l3_caches(&buf[..30]), vec![]);
    }

    #[test]
    fn mask_outside_the_system_is_dropped() {
        let caches = [(96 * MB, 0xFFFFu64), (32 * MB, 0xFFFF_0000)];
        assert_eq!(pick(&caches, 0xFFFF_0000), None);
        assert_eq!(pick(&caches, 0xFF_FFFF), Some(Pick { mask: 0xFFFF, big_mb: 96, small_mb: 32 }));
    }

    #[test]
    fn ini_key_reads_like_the_live_controls() {
        assert_eq!(ini_value(""), None);
        assert_eq!(ini_value("xr_vcache_affinity=0\n"), Some(0));
        assert_eq!(ini_value("\u{feff}xr_vcache_affinity = 0\r\n"), Some(0));
        assert_eq!(ini_value("xr_vcache_affinity=0\nxr_vcache_affinity=1\n"), Some(1));
        assert_eq!(ini_value("xr_vcache_affinity_x=0\n"), None);
        assert_eq!(ini_value("xr_vcache_affinity=off\n"), None);
        assert_eq!(ini_value("a=1\nxr_vcache_affinity=0 ; off\nb=2\n"), Some(0));
    }
}
