//! The names Lightroom Classic gives its colour labels in each language it offers. A Lightroom catalog and `xmp:Label`
//! hold a label as that name only, so reading one back to its colour needs the names.
//!
//! Source: the default Color Label Set as Lightroom Classic 16.0 (macOS) shows it after switching its language, read
//! from its Edit Color Label Set dialog; the German names were also read from a catalog it wrote. Only names seen there
//! are listed: another word for a colour may mean another colour to the person who typed it.

use unicode_normalization::UnicodeNormalization;

use crate::ColorLabel;

/// Red, yellow, green, blue, purple. English is each colour's own name ([`ColorLabel::parse`]).
const NAMES: [[&str; 5]; 15] = [
    // German
    ["Rot", "Gelb", "Grün", "Blau", "Lila"],
    // French
    ["Rouge", "Jaune", "Vert", "Bleu", "Violet"],
    // Japanese
    ["レッド", "イエロー", "グリーン", "ブルー", "パープル"],
    // Chinese (Simplified)
    ["红色", "黄色", "绿色", "蓝色", "紫色"],
    // Chinese (Traditional)
    ["紅色", "黃色", "綠色", "藍色", "紫色"],
    // Dutch
    ["Rood", "Geel", "Groen", "Blauw", "Paars"],
    // Italian
    ["Rossa", "Gialla", "Verde", "Blu", "Viola"],
    // Korean
    ["빨강", "노랑", "초록", "파랑", "자주"],
    // Portuguese
    ["Vermelho", "Amarelo", "Verde", "Azul", "Púrpura"],
    // Spanish
    ["Roja", "Amarilla", "Verde", "Azul", "Púrpura"],
    // Swedish
    ["Röd", "Gul", "Grön", "Blå", "Lila"],
    // Russian
    ["Красный", "Желтый", "Зеленый", "Синий", "Фиолетовый"],
    // Thai
    ["สีแดง", "สีเหลือง", "สีเขียว", "สีน้ำเงิน", "สีม่วง"],
    // Polish
    ["Czerwony", "Żółty", "Zielony", "Niebieski", "Fioletowy"],
    // Norwegian
    ["Rød", "Gul", "Grønn", "Blå", "Lilla"],
];

/// A name as it is compared: without surrounding blanks, composed, in lower case.
fn folded(name: &str) -> String {
    name.trim().nfc().flat_map(char::to_lowercase).collect()
}

/// The colour `name` is Lightroom's default name for, in any of its languages but English.
pub(crate) fn default_label(name: &str) -> Option<ColorLabel> {
    let name = folded(name);
    NAMES.iter().find_map(|language| ColorLabel::ALL.into_iter().zip(language).find(|(_, n)| folded(n) == name).map(|(l, _)| l))
}

/// Whether `name` is Lightroom's default name for a colour in one of its languages but English.
pub fn is_lightroom_label_name(name: &str) -> bool {
    default_label(name).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_built_in_name_stands_for_two_colours() {
        let mut seen = std::collections::HashMap::new();
        let english = ColorLabel::ALL.map(|l| format!("{l:?}"));
        for language in NAMES.iter().copied().chain([english.each_ref().map(String::as_str)]) {
            for (label, name) in ColorLabel::ALL.into_iter().zip(language) {
                let first = *seen.entry(folded(name)).or_insert(label);
                assert_eq!(first, label, "{name} is listed for two colours");
            }
        }
    }
}
