//! Resolution scale factors for VR HUD panel offscreen textures (`cvr-gpu::hud_panel`).
//!
//! Lowering a channel's scale reduces its `[Slot; 3]` (`canvas`, `raw`, `blur`, `blur_temp`)
//! D3D12 allocation footprint quadratically (~382.5 MiB per active channel at `3072x3264`),
//! while leaving `VEHICLE_MINIMAP` untouched (it already caps to its native texture size).
use std::sync::atomic::{AtomicU8, Ordering};

const MAIN_CHANNEL: u32 = 0;
const VEHICLE_MINIMAP_CHANNEL: u32 = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum MainHudScale {
    #[default]
    Full = 0,
    Scale09 = 1,
    Scale08 = 2,
    Scale07 = 3,
    Scale06 = 4,
    Scale05 = 5,
}

impl MainHudScale {
    pub const COUNT: usize = 6;

    pub fn from_index(value: i32) -> Self {
        match value {
            1 => Self::Scale09,
            2 => Self::Scale08,
            3 => Self::Scale07,
            4 => Self::Scale06,
            5 => Self::Scale05,
            _ => Self::Full,
        }
    }

    pub fn from_scale(scale: f32) -> Self {
        if !scale.is_finite() {
            return Self::Full;
        }
        let choices = [1.0f32, 0.9, 0.8, 0.7, 0.6, 0.5];
        let mut best_idx = 0usize;
        let mut best_diff = f32::MAX;
        for (idx, c) in choices.iter().enumerate() {
            let d = (scale - c).abs();
            if d < best_diff {
                best_diff = d;
                best_idx = idx;
            }
        }
        Self::from_index(best_idx as i32)
    }

    pub fn factor(self) -> f32 {
        match self {
            Self::Full => 1.0,
            Self::Scale09 => 0.9,
            Self::Scale08 => 0.8,
            Self::Scale07 => 0.7,
            Self::Scale06 => 0.6,
            Self::Scale05 => 0.5,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum AuxHudScale {
    #[default]
    Full = 0,
    Scale075 = 1,
    Scale05 = 2,
}

impl AuxHudScale {
    pub const COUNT: usize = 3;

    pub fn from_index(value: i32) -> Self {
        match value {
            1 => Self::Scale075,
            2 => Self::Scale05,
            _ => Self::Full,
        }
    }

    pub fn from_scale(scale: f32) -> Self {
        if !scale.is_finite() {
            return Self::Full;
        }
        let choices = [1.0f32, 0.75, 0.5];
        let mut best_idx = 0usize;
        let mut best_diff = f32::MAX;
        for (idx, c) in choices.iter().enumerate() {
            let d = (scale - c).abs();
            if d < best_diff {
                best_diff = d;
                best_idx = idx;
            }
        }
        Self::from_index(best_idx as i32)
    }

    pub fn factor(self) -> f32 {
        match self {
            Self::Full => 1.0,
            Self::Scale075 => 0.75,
            Self::Scale05 => 0.5,
        }
    }
}

static MAIN_SCALE: AtomicU8 = AtomicU8::new(MainHudScale::Full as u8);
static AUX_SCALE: AtomicU8 = AtomicU8::new(AuxHudScale::Full as u8);

pub fn selected_main() -> MainHudScale {
    MainHudScale::from_index(i32::from(MAIN_SCALE.load(Ordering::Acquire)))
}

pub fn select_main(scale: MainHudScale) {
    MAIN_SCALE.store(scale as u8, Ordering::Release);
}

pub fn selected_aux() -> AuxHudScale {
    AuxHudScale::from_index(i32::from(AUX_SCALE.load(Ordering::Acquire)))
}

pub fn select_aux(scale: AuxHudScale) {
    AUX_SCALE.store(scale as u8, Ordering::Release);
}

/// Returns the canvas scale factor to apply to HUD channel `channel`.
pub fn scale_for_channel(channel: u32) -> f32 {
    if channel == VEHICLE_MINIMAP_CHANNEL {
        1.0
    } else if channel == MAIN_CHANNEL {
        selected_main().factor()
    } else {
        selected_aux().factor()
    }
}

/// Computes an even texture extent for `width` x `height` scaled by `scale`, clamped cleanly.
pub fn scaled_extent(width: u32, height: u32, scale: f32) -> (u32, u32) {
    if width == 0 || height == 0 || !scale.is_finite() || (scale - 1.0).abs() < 1e-4 {
        return (width, height);
    }
    let scale = scale.clamp(0.25, 1.0);
    let scale_dim = |v: u32| -> u32 {
        let min_dim = v.min(64);
        let even = (((v as f32 * scale) * 0.5).round() as u32).saturating_mul(2);
        even.clamp(min_dim, v)
    };
    (scale_dim(width), scale_dim(height))
}

pub(crate) fn parse_main(line: &[u8]) -> Option<MainHudScale> {
    let line = std::str::from_utf8(line).ok()?.trim_start_matches('\u{feff}');
    let (key, value) = line.split_once('=')?;
    if key.trim() != "xr_hud_main_scale" {
        return None;
    }
    let value = value.split([';', '#']).next().unwrap_or("").trim();
    Some(value.parse::<f32>().map_or(MainHudScale::Full, MainHudScale::from_scale))
}

pub(crate) fn parse_aux(line: &[u8]) -> Option<AuxHudScale> {
    let line = std::str::from_utf8(line).ok()?.trim_start_matches('\u{feff}');
    let (key, value) = line.split_once('=')?;
    if key.trim() != "xr_hud_aux_scale" {
        return None;
    }
    let value = value.split([';', '#']).next().unwrap_or("").trim();
    Some(value.parse::<f32>().map_or(AuxHudScale::Full, AuxHudScale::from_scale))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_main_and_aux_scales_and_rounds_to_even_extents() {
        assert_eq!(parse_main(b"xr_hud_main_scale = 1.00"), Some(MainHudScale::Full));
        assert_eq!(parse_main(b"xr_hud_main_scale = 0.9"), Some(MainHudScale::Scale09));
        assert_eq!(parse_main(b"xr_hud_main_scale = 0.80 ; comment"), Some(MainHudScale::Scale08));
        assert_eq!(parse_main(b"xr_hud_main_scale = 0.70"), Some(MainHudScale::Scale07));
        assert_eq!(parse_main(b"xr_hud_main_scale = 0.60"), Some(MainHudScale::Scale06));
        assert_eq!(parse_main(b"xr_hud_main_scale = 0.50"), Some(MainHudScale::Scale05));
        assert_eq!(parse_main(b"xr_hud_main_scale = bad"), Some(MainHudScale::Full));
        assert_eq!(parse_main(b"xr_hud_main_scale_x = 0.5"), None);

        assert_eq!(parse_aux(b"xr_hud_aux_scale = 1.00"), Some(AuxHudScale::Full));
        assert_eq!(parse_aux(b"xr_hud_aux_scale = 0.75"), Some(AuxHudScale::Scale075));
        assert_eq!(parse_aux(b"xr_hud_aux_scale = 0.50"), Some(AuxHudScale::Scale05));
        assert_eq!(parse_aux(b"xr_hud_aux_scale = bad"), Some(AuxHudScale::Full));
        assert_eq!(parse_aux(b"xr_hud_main_scale = 0.50"), None);

        assert_eq!(scaled_extent(3072, 3264, 1.0), (3072, 3264));
        assert_eq!(scaled_extent(3072, 3264, 0.9), (2764, 2938));
        assert_eq!(scaled_extent(3072, 3264, 0.8), (2458, 2612));
        assert_eq!(scaled_extent(3072, 3264, 0.75), (2304, 2448));
        assert_eq!(scaled_extent(3072, 3264, 0.7), (2150, 2284));
        assert_eq!(scaled_extent(3072, 3264, 0.6), (1844, 1958));
        assert_eq!(scaled_extent(3072, 3264, 0.5), (1536, 1632));
    }
}
