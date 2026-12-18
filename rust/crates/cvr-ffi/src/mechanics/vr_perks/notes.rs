//! Localized `[VR]` perk card notes for all 19 Cyberpunk 2077 UI languages, rendered directly at the top
//! of each adapted perk's detail card in `menu_character.rs`.
//!
//! Keyed strictly by exact `gamedataNewPerkType` enum member name (never by translated title or index),
//! displaying active vs unlock-level status based on the player's actual bought level.

use std::collections::HashMap;
use std::sync::OnceLock;

/// Exact `gamedataNewPerkType` keys paired with minimum perk level required for the VR behavior to be active.
const PERK_MIN_LEVELS: &[(&str, usize)] = &[
    // Group A: P0 Deep VR Mechanics (7)
    ("Body_Master_Perk_5", 1),
    ("Reflexes_Right_Milestone_3", 2),
    ("Tech_Right_Milestone_3", 3),
    ("Intelligence_Left_Perk_3_4", 1),
    ("Cool_Central_Perk_1_1", 1),
    ("Cool_Inbetween_Right_3", 1),
    ("Cool_Right_Perk_3_2", 1),
    // Group B: P1 Shooting, VR-ADS, Reload & Smart Weapons (17 + 2 shared reload rule)
    ("Body_Left_Milestone_2", 2),
    ("Body_Left_Perk_2_1", 1),
    ("Body_Left_Perk_3_1", 1),
    ("Reflexes_Left_Milestone_2", 1),
    ("Reflexes_Left_Perk_2_2", 1),
    ("Reflexes_Left_Perk_2_3", 1),
    ("Reflexes_Left_Perk_2_4", 1),
    ("Reflexes_Left_Milestone_3", 1),
    ("Reflexes_Central_Perk_1_2", 1),
    ("Reflexes_Central_Perk_1_4", 1),
    ("Reflexes_Master_Perk_2", 1),
    ("Intelligence_Right_Perk_2_2", 1),
    ("Cool_Left_Milestone_2", 2),
    ("Cool_Inbetween_Left_2", 1),
    ("Cool_Left_Perk_2_2", 1),
    ("Cool_Left_Milestone_3", 3),
    ("Cool_Left_Perk_3_1", 1),
    ("Cool_Left_Perk_3_2", 1),
    ("Cool_Master_Perk_2", 1),
    // Group C: P2 Melee, Quake, Grenades, Throwing & Tech Support (16)
    ("Body_Left_Perk_3_2", 1),
    ("Body_Right_Perk_2_2", 1),
    ("Body_Right_Perk_2_3", 1),
    ("Body_Right_Perk_2_4", 1),
    ("Body_Right_Milestone_3", 2),
    ("Body_Right_Perk_3_1", 1),
    ("Body_Master_Perk_1", 1),
    ("Reflexes_Right_Perk_2_2", 1),
    ("Reflexes_Right_Perk_3_1", 1),
    ("Reflexes_Right_Perk_3_3", 1),
    ("Tech_Left_Milestone_3", 1),
    ("Tech_Right_Perk_3_1", 1),
    ("Tech_Right_Perk_3_2", 1),
    ("Cool_Right_Perk_2_3", 1),
    ("Cool_Right_Milestone_3", 1),
    ("Espionage_Central_Perk_1_2", 1),
];

struct LangPack {
    active: String,
    unlock_lv: String,
    behavior: String,
    notes: HashMap<String, String>,
}

static I18N: OnceLock<HashMap<String, LangPack>> = OnceLock::new();

fn i18n() -> &'static HashMap<String, LangPack> {
    I18N.get_or_init(|| {
        let Ok(root) = serde_json::from_str::<serde_json::Value>(include_str!("perk_notes_i18n.json")) else {
            return HashMap::new();
        };
        let Some(langs) = root.as_object() else {
            return HashMap::new();
        };
        let mut out = HashMap::with_capacity(langs.len());
        for (lang, obj) in langs {
            let Some(m) = obj.as_object() else { continue };
            let active = m.get("active").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            let unlock_lv = m.get("unlock_lv").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            let behavior = m.get("behavior").and_then(|v| v.as_str()).unwrap_or_default().to_string();
            let mut notes = HashMap::new();
            if let Some(nm) = m.get("notes").and_then(|v| v.as_object()) {
                for (k, v) in nm {
                    if let Some(s) = v.as_str() {
                        notes.insert(k.clone(), s.to_string());
                    }
                }
            }
            out.insert(lang.clone(), LangPack { active, unlock_lv, behavior, notes });
        }
        out
    })
}

/// Return `(header_line, body_text, active_now)` for the perk detail card in the active Cyberpunk UI language
/// (`en-us`, `ru-ru`, `ar-ar`, `cz-cz`, `de-de`, `es-es`, `es-mx`, `fr-fr`, `hu-hu`, `it-it`, `jp-jp`, `kr-kr`,
/// `pl-pl`, `pt-br`, `th-th`, `tr-tr`, `ua-ua`, `zh-cn`, `zh-tw`), falling back cleanly to `en-us`.
pub(in crate::mechanics) fn perk_card_note(
    enum_name: &str,
    bought_level: usize,
    lang_code: &str,
) -> Option<(String, &'static str, bool)> {
    let min_level = PERK_MIN_LEVELS
        .iter()
        .find(|(k, _)| *k == enum_name)
        .map(|(_, lv)| *lv)?;
    let map = i18n();
    let en = map.get("en-us")?;
    let pack = map.get(lang_code).unwrap_or(en);
    let body = pack
        .notes
        .get(enum_name)
        .or_else(|| en.notes.get(enum_name))?
        .as_str();
    let active = bought_level >= min_level;
    let header = if active {
        pack.active.clone()
    } else if min_level > 1 {
        pack.unlock_lv.replace("{lv}", &min_level.to_string())
    } else {
        pack.behavior.clone()
    };
    Some((header, body, active))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_19_LANGS: [&str; 19] = [
        "en-us", "ru-ru", "ar-ar", "cz-cz", "de-de", "es-es", "es-mx", "fr-fr", "hu-hu",
        "it-it", "jp-jp", "kr-kr", "pl-pl", "pt-br", "th-th", "tr-tr", "ua-ua", "zh-cn", "zh-tw",
    ];

    #[test]
    fn all_42_perk_notes_are_translated_across_all_19_languages() {
        assert_eq!(PERK_MIN_LEVELS.len(), 42);
        let map = i18n();
        assert_eq!(map.len(), ALL_19_LANGS.len());
        let mut seen = std::collections::HashSet::new();
        for &(k, min_lv) in PERK_MIN_LEVELS {
            assert!(seen.insert(k), "duplicate VR perk note key: {k}");
            assert!((1..=3).contains(&min_lv));
        }
        for lang in ALL_19_LANGS {
            let pack = map.get(lang).unwrap_or_else(|| panic!("missing language pack: {lang}"));
            assert!(!pack.active.trim().is_empty(), "{lang}: empty active header");
            assert!(pack.unlock_lv.contains("{lv}"), "{lang}: unlock_lv missing {{lv}}");
            assert!(!pack.behavior.trim().is_empty(), "{lang}: empty behavior header");
            assert_eq!(pack.notes.len(), 42, "{lang}: expected 42 notes, got {}", pack.notes.len());
            for &(k, min_lv) in PERK_MIN_LEVELS {
                let (hdr_act, body, active) = perk_card_note(k, min_lv, lang)
                    .unwrap_or_else(|| panic!("missing note {k} in {lang}"));
                assert!(active && !hdr_act.is_empty() && !body.trim().is_empty());
                if min_lv > 1 {
                    let (hdr_lock, _, locked_act) = perk_card_note(k, 0, lang).unwrap();
                    assert!(!locked_act && !hdr_lock.contains("{lv}") && hdr_lock.contains(&min_lv.to_string()));
                }
            }
        }
        // Spot-check distinct localized outputs + fallback to en-us.
        let (hdr_ru, body_ru, _) = perk_card_note("Cool_Left_Milestone_3", 3, "ru-ru").unwrap();
        assert_eq!(hdr_ru, "[VR] Активно");
        assert!(body_ru.contains("5°"));
        let (hdr_jp, _, _) = perk_card_note("Cool_Left_Milestone_3", 3, "jp-jp").unwrap();
        assert_eq!(hdr_jp, "[VR] 有効");
        let (hdr_fb, _, _) = perk_card_note("Cool_Left_Milestone_3", 3, "xx-xx").unwrap();
        assert_eq!(hdr_fb, "[VR] Active");
    }
}
