//! Monowire controls and lossless swing-speed edits for the settings menu.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Settings {
    pub sensitivity: f32,
    pub reach: f32,
    pub tempo: f32,
    pub triggers: bool,
    pub travel: f32,
    pub quick_draw: bool,
    pub hint_delay: f32,
    pub pull_rumble: f32,
    pub trigger_scale: f32,
    pub far_width: f32,
    pub vanish: bool,
}
impl Settings {
    pub const DEFAULT: Self = Self {
        sensitivity: 1.,
        reach: 1.,
        tempo: cvr_settings::monowire::DEFAULT,
        triggers: true,
        travel: 0.105,
        quick_draw: true,
        hint_delay: 2.,
        pull_rumble: 0.14,
        trigger_scale: 0.90,
        far_width: 6.4,
        vanish: true,
    };
    pub fn parse(text: &str) -> Option<Self> {
        let mut cfg = Self::DEFAULT;
        let mut found = false;
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.split([';', '#']).next()?.trim();
            if line.is_empty() || line.starts_with('[') {
                continue;
            }
            let (key, value) = line.split_once('=')?;
            let value = value.trim();
            let number = || value.parse::<f32>().ok().filter(|n| n.is_finite());
            let option = |yes, no| match value {
                v if v == yes => Some(true),
                v if v == no => Some(false),
                _ => None,
            };
            match key.trim() {
                "draw_hint_delay" => cfg.hint_delay = number()?.clamp(0., 30.),
                "pull_rumble" => cfg.pull_rumble = number()?.clamp(0., 0.4),
                "trigger_scale" => cfg.trigger_scale = number()?.clamp(0.7, 1.3),
                "quick_draw" => cfg.quick_draw = option("1", "0")?,
                "recovery" => cfg.vanish = option("vanish", "return")?,
                "far_width" => cfg.far_width = number()?.clamp(1., 9.),
                "travel_cm" => cfg.travel = number()?.clamp(5., 30.) * 0.01,
                "deploy" => cfg.triggers = option("triggers", "grips")?,
                // Ignore retired keys in existing files without discarding other settings.
                "native_pose" | "scissors" | "record" | "style" | "draw" | "mode" | "grips"
                | "join" => continue,
                "sensitivity" => cfg.sensitivity = number()?.clamp(0.5, 2.),
                "reach" => cfg.reach = number()?.clamp(0.5, 1.),
                "tempo" => {
                    use cvr_settings::monowire::{MAX, MIN};
                    cfg.tempo = number()?.clamp(MIN, MAX);
                }
                _ => return None,
            }
            found = true;
        }
        found.then_some(cfg)
    }

    fn read_ini(path: &std::path::Path) -> std::io::Result<String> {
        use std::io::Read;
        let mut text = String::new();
        std::fs::File::open(path)?
            .take(16 * 1024 + 1)
            .read_to_string(&mut text)?;
        if text.len() > 16 * 1024 {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        Ok(text)
    }

    pub fn from_file(path: &std::path::Path) -> Option<Self> {
        Self::parse(&Self::read_ini(path).ok()?)
    }

    // Replace the last active value, as parse() does. Keep the BOM, comments,
    // manual tuning, whitespace and line endings byte-for-byte everywhere else.
    fn with_tempo(text: &str, speed: f32) -> Option<String> {
        use cvr_settings::monowire::{MAX, MIN};
        if !(MIN..=MAX).contains(&speed) {
            return None;
        }
        let mut out = text.to_string();
        let mut start = 0;
        let mut target = None;
        for line in text.split_inclusive('\n') {
            let body = line.split(['#', ';']).next()?;
            if let Some((key, raw)) = body.split_once('=') {
                if key.trim_start_matches('\u{feff}').trim() == "tempo" {
                    let i = start + key.len() + 1 + raw.len() - raw.trim_start().len();
                    target = Some(i..i + raw.trim().len());
                }
            }
            start += line.len();
        }
        let value = format!("{speed:.3}");
        if let Some(range) = target {
            out.replace_range(range, &value);
        } else {
            let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
            if !out.is_empty() && !out.ends_with('\n') {
                out.push_str(eol);
            }
            out.push_str(&format!("tempo={value}{eol}"));
        }
        (out.len() <= 16 * 1024).then_some(out)
    }

    pub fn save_tempo(path: &std::path::Path, speed: f32) -> std::io::Result<Self> {
        use std::fs::{self, OpenOptions};
        use std::io::{ErrorKind, Write};
        let load = || match Self::read_ini(path) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        };
        let before = load()?;
        let text = before.as_deref().unwrap_or_default();
        if before.is_some() && Self::parse(text).is_none() {
            return Err(ErrorKind::InvalidData.into());
        }
        let updated = Self::with_tempo(text, speed).ok_or(ErrorKind::InvalidInput)?;
        let cfg = Self::parse(&updated).ok_or(ErrorKind::InvalidData)?;
        if updated == text {
            return Ok(cfg);
        }
        let tmp = path.with_extension(format!("ini.{}.tmp", std::process::id()));
        let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        let save = || {
            let written = file.write_all(updated.as_bytes());
            drop(file);
            written?;
            if load()? != before {
                return Err(ErrorKind::WouldBlock.into());
            }
            fs::rename(&tmp, path)
        };
        if let Err(e) = save() {
            let _ = fs::remove_file(tmp);
            return Err(e);
        }
        Ok(cfg)
    }
}

#[cfg(test)]
mod menu_tests {
    use super::Settings;

    #[test]
    fn speed_edits_preserve_comments_encoding_and_the_last_key_wins() {
        let original =
            "\u{feff}tempo=0.8\r\n# tempo=1\r\ntempo  =  0.912 \t; speed\r\nquick_draw=1\r\n";
        let result = Settings::with_tempo(original, 1.15).unwrap();
        assert_eq!(result, original.replace("0.912", "1.150"));
        let mut expected = Settings::parse(original).unwrap();
        expected.tempo = 1.15;
        assert_eq!(Settings::parse(&result), Some(expected));
        assert_eq!(
            Settings::with_tempo("\u{feff}tempo=1", 0.912).unwrap(),
            "\u{feff}tempo=0.912"
        );
        assert_eq!(
            Settings::with_tempo("quick_draw=1", 1.).unwrap(),
            "quick_draw=1\ntempo=1.000\n"
        );
        assert!(Settings::with_tempo("tempo=1", f32::NAN).is_none());
        assert!(Settings::with_tempo("tempo=1", 1.501).is_none());
    }

    #[test]
    fn speed_saves_round_trip_and_refuse_corrupt_files() {
        let dir = std::env::temp_dir().join(format!("wire-speed-test-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("monowire.ini");
        for speed in [0.65, 1.5, 0.912] {
            let saved = Settings::save_tempo(&path, speed).unwrap();
            assert_eq!(saved.tempo, speed);
            assert_eq!(Settings::from_file(&path), Some(saved));
        }
        for bad in [
            "tempo=bad\n",
            "other_key=1\n",
            "",
            &"#".repeat(16 * 1024 + 1),
        ] {
            std::fs::write(&path, bad).unwrap();
            assert!(Settings::save_tempo(&path, 1.).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
        }
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
