//! TweakDB records kept alive: each record of the database gets PIN strong references of the guard's own, so a release
//! by someone who held none cannot destroy it; records made later get theirs within ten seconds.
//!
//! A record destroyed that way stayed in the database: the next lookup of it crashed the game (an NPC's
//! Character.prevention_police_rifle_ma read on a job thread by its ragdoll impact's script, 11-29; an inventory item's
//! record in the belt's GetItemQuantityByTag, 11-28). Records are never destroyed while the game runs, so the pins
//! change nothing else (they are left at exit).
use red4ext_abi::handle::RefCnt;
use std::collections::HashMap;
use std::sync::atomic::Ordering::*;
use std::sync::OnceLock;
use std::time::Duration;

/// The guard's own strong references per record.
const PIN: u32 = 0x10000;
/// How often new records are looked for.
const EVERY: Duration = Duration::from_secs(10);

/// The guard's thread, started once the TweakDB is there (from the mechanics' update).
pub(crate) fn start() {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.get().is_some() || red4ext_abi::tweakdb::get().is_null() {
        return;
    }
    STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new().name("cvr record guard".into()).spawn(run);
    });
}

fn run() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
    // SAFETY: this thread's own priority.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    // the counts each record had when it was pinned (a record replaced in the database has new counts: pinned again)
    let mut pinned: HashMap<u64, usize> = HashMap::new();
    loop {
        let db = red4ext_abi::tweakdb::get();
        if !db.is_null() {
            // SAFETY: the live TweakDB, walked under its records lock; the counts are atomics shared with the game.
            unsafe {
                red4ext_abi::tweakdb::for_each_record(db, |id, instance, counts: &RefCnt| {
                    let at = counts as *const RefCnt as usize;
                    if instance.is_null() || pinned.get(&id) == Some(&at) {
                        return;
                    }
                    // a live record (its count above zero) gets its pins; a dead one is left as it is
                    let mut uses = counts.strong.load(Acquire);
                    while uses != 0 {
                        match counts.strong.compare_exchange(uses, uses + PIN, AcqRel, Acquire) {
                            Ok(_) => {
                                pinned.insert(id, at);
                                break;
                            }
                            Err(now) => uses = now,
                        }
                    }
                });
            }
        }
        std::thread::sleep(EVERY);
    }
}
