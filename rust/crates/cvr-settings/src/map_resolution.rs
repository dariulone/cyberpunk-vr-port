//! Resolution of the embedded 3D world map, sampled when it opens.
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum MapResolution {
    #[default]
    High,
    Medium,
}

impl MapResolution {
    pub fn from_setting(value: i32) -> Self {
        match value {
            1 => Self::Medium,
            _ => Self::High,
        }
    }

    pub fn dimensions(self) -> (u32, u32) {
        match self {
            Self::High => (2560, 1440),
            Self::Medium => (1920, 1080),
        }
    }
}

static SAVED: AtomicU8 = AtomicU8::new(MapResolution::High as u8);

pub fn selected() -> MapResolution {
    MapResolution::from_setting(i32::from(SAVED.load(Ordering::Acquire)))
}

pub fn select(resolution: MapResolution) {
    SAVED.store(resolution as u8, Ordering::Release);
}

pub(crate) fn parse(line: &[u8]) -> Option<MapResolution> {
    let line = std::str::from_utf8(line).ok()?.trim_start_matches('\u{feff}');
    let (key, value) = line.split_once('=')?;
    if key.trim() != "xr_map_resolution" {
        return None;
    }
    let value = value.split([';', '#']).next().unwrap_or("").trim();
    Some(MapResolution::from_setting(value.parse().unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_and_invalid_settings_keep_the_ui_and_dimensions_in_sync() {
        assert_eq!(parse(b"xr_map_resolution = 0"), Some(MapResolution::High));
        assert_eq!(parse(b"xr_map_resolution = 1 ; medium"), Some(MapResolution::Medium));
        assert_eq!(parse(b"xr_map_resolution = 2"), Some(MapResolution::High));
        assert_eq!(parse(b"xr_map_resolution = broken"), Some(MapResolution::High));
        assert_eq!(parse(b"xr_map_resolution_alt = 1"), None);
        assert_eq!(MapResolution::default().dimensions(), (2560, 1440));
        assert_eq!(MapResolution::Medium.dimensions(), (1920, 1080));
    }
}
