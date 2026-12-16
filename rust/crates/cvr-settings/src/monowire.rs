//! Monowire speed shared by the VR settings recorder and the F10 panel.
//! Only the game thread reads or writes the INI. A drag leaves one final edit.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const DEFAULT: f32 = 1.365;
pub const MIN: f32 = 0.65;
pub const MAX: f32 = 1.50;
const SETTLE: Duration = Duration::from_millis(150);

struct Panel {
    saved: f32,
    edit: Option<(f32, Instant)>,
    failed: bool,
}

impl Panel {
    const NEW: Self = Self { saved: DEFAULT, edit: None, failed: false };

    fn value(&self) -> f32 {
        self.edit.map_or(self.saved, |e| e.0)
    }

    fn set(&mut self, value: f32, now: Instant) {
        if value.is_finite() {
            let speed = (value.clamp(MIN, MAX) * 1000.).round() / 1000.;
            self.edit = Some((speed, now));
            self.failed = false;
        }
    }

    fn due(&self, now: Instant, flush: bool) -> Option<(f32, Instant)> {
        self.edit.filter(|&(_, at)| flush || now.duration_since(at) >= SETTLE)
    }

    // A newer drag can arrive on the render thread while the file is saved.
    fn finish(&mut self, sent: (f32, Instant), ok: bool) {
        if ok {
            self.saved = sent.0;
        }
        if self.edit == Some(sent) {
            self.edit = None;
            self.failed = !ok;
        }
    }
}

static PANEL: Mutex<Panel> = Mutex::new(Panel::NEW);
static REQUEST: AtomicBool = AtomicBool::new(false);

/// A snapshot for both menus, even when the implant is unequipped.
pub fn speed() -> (f32, bool) {
    REQUEST.store(true, Ordering::Release);
    let p = PANEL.lock().unwrap_or_else(|e| e.into_inner());
    (p.value(), p.failed)
}

pub fn set_speed(value: f32) {
    PANEL.lock().unwrap_or_else(|e| e.into_inner()).set(value, Instant::now());
    REQUEST.store(true, Ordering::Release);
}

pub fn loaded(value: f32) {
    PANEL.lock().unwrap_or_else(|e| e.into_inner()).saved = value;
}

/// Run from the game frame, including in the lobby and while time is paused.
/// Never hold the panel lock across a file operation or a rig lock.
pub fn service(flush: bool, refresh: impl FnOnce(), save: impl FnOnce(f32) -> bool) {
    if !flush && !REQUEST.swap(false, Ordering::AcqRel) {
        return;
    }
    let edit = {
        let p = PANEL.lock().unwrap_or_else(|e| e.into_inner());
        if p.edit.is_some() {
            REQUEST.store(true, Ordering::Release);
        }
        p.due(Instant::now(), flush)
    };
    if let Some(sent) = edit {
        let ok = save(sent.0);
        PANEL.lock().unwrap_or_else(|e| e.into_inner()).finish(sent, ok);
    } else if !flush {
        refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_coalesces_and_newer_edits_survive_an_in_flight_save() {
        let mut p = Panel::NEW;
        let t = Instant::now();
        p.set(0.7, t);
        p.set(1.1029, t + SETTLE);
        assert!(p.due(t + SETTLE, false).is_none());
        assert_eq!(p.value(), 1.103);
        let sent = p.due(t + SETTLE * 2, false).unwrap();
        p.set(1.4, t + SETTLE * 2);
        p.finish(sent, true);
        assert_eq!(p.value(), 1.4);
        let last = p.due(t + SETTLE * 2, true).unwrap();
        p.finish(last, false);
        assert!(p.failed);
        assert_eq!(p.value(), 1.103);
    }

    #[test]
    fn limits_and_speed_reset() {
        let mut p = Panel::NEW;
        for (requested, shown) in [(0., MIN), (10., MAX), (f32::NAN, MAX), (DEFAULT, DEFAULT)] {
            p.set(requested, Instant::now());
            assert_eq!(p.value(), shown);
        }
    }
}
