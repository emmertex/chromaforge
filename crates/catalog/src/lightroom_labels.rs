//! The names Lightroom Classic gives its colour labels in each language it offers. A Lightroom catalog and `xmp:Label`
//! hold a label as that name only, so reading one back to its colour needs the names.
//!
//! Source: the default Color Label Set as Lightroom Classic 16.0 (macOS) shows it after switching its language, read
//! from its Edit Color Label Set dialog; the German names were also read from a catalog it wrote. Only names seen there
//! are listed: another word for a colour may mean another colour to the person who typed it.

use std::collections::{BTreeMap, HashMap};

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

/// English, for which a catalog needs no names of its own.
const ENGLISH: [&str; 5] = ["Red", "Yellow", "Green", "Blue", "Purple"];

/// The label names an empty catalog takes from one whose photos have `labels` (one for each photo that has one), as the table
/// spells them: all five of the only language that has every name found, else of each colour that was found the name most photos
/// have (the first of the table for a tie). Names of no language are passed over, and nothing is said of a colour that keeps
/// its English name.
pub fn names_to_adopt<'a>(labels: impl Iterator<Item = &'a str>) -> Vec<(ColorLabel, &'static str)> {
    let mut photos: HashMap<&str, u64> = HashMap::new();
    for l in labels {
        let n = photos.entry(l).or_default();
        *n = n.saturating_add(1);
    }
    let mut found: BTreeMap<String, u64> = BTreeMap::new();
    for (name, n) in photos {
        let sum = found.entry(folded(name)).or_default();
        *sum = sum.saturating_add(n);
    }
    let languages = || std::iter::once(&ENGLISH).chain(&NAMES);
    let has = |language: &[&str; 5], name: &str| language.iter().any(|n| folded(n) == name);
    found.retain(|name, _| languages().any(|l| has(l, name)));
    if found.is_empty() {
        return Vec::new();
    }
    let mut whole = languages().filter(|l| found.keys().all(|name| has(l, name)));
    let names: Vec<(ColorLabel, &'static str)> = match (whole.next(), whole.next()) {
        (Some(only), None) => ColorLabel::ALL.into_iter().zip(only.iter().copied()).collect(),
        _ => (ColorLabel::ALL.into_iter().enumerate())
            .filter_map(|(at, label)| {
                let mut best: Option<(u64, &'static str)> = None;
                for name in languages().filter_map(|l| l.get(at).copied()) {
                    if let Some(n) = found.get(&folded(name)).copied()
                        && best.is_none_or(|(most, _)| n > most)
                    {
                        best = Some((n, name));
                    }
                }
                best.map(|(_, name)| (label, name))
            })
            .collect(),
    };
    names.into_iter().filter(|(label, name)| ColorLabel::parse(name) != Some(*label)).collect()
}

/// Whether `name` is Lightroom's default name for a colour in one of its languages but English.
pub fn is_lightroom_label_name(name: &str) -> bool {
    default_label(name).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adopted(labels: &[&str]) -> Vec<(ColorLabel, &'static str)> {
        names_to_adopt(labels.iter().copied())
    }

    #[test]
    fn the_names_of_one_language_bring_all_five_of_it() {
        let german = adopted(&["Lila", " rot ", "To print", ""]);
        assert_eq!(german.iter().map(|(_, n)| *n).collect::<Vec<_>>(), ["Rot", "Gelb", "Grün", "Blau", "Lila"]);
        assert_eq!(german.iter().map(|(l, _)| *l).collect::<Vec<_>>(), ColorLabel::ALL);
        // (decomposed, as macOS may hand it over)
        assert_eq!(adopted(&["Gru\u{308}n"]), german);
    }

    #[test]
    fn names_of_several_languages_or_of_none_for_sure_are_taken_colour_by_colour() {
        use ColorLabel::*;
        assert_eq!(adopted(&["Lila"]), [(Purple, "Lila")], "German or Swedish");
        assert_eq!(adopted(&["Rouge", "Rot", "Rouge", "Jaune", "Gelb", "GELB"]), [(Red, "Rouge"), (Yellow, "Gelb")]);
        assert_eq!(adopted(&["Red", "Red", "Rot", "Blau", "To print", "To print"]), [(Blue, "Blau")], "most are English");
    }

    #[test]
    fn english_names_and_names_of_no_language_change_nothing() {
        for labels in [&["Red", "purple"][..], &["To print", "Approved"], &[""], &[]] {
            assert_eq!(adopted(labels), [], "{labels:?}");
        }
        assert!(ENGLISH.iter().zip(ColorLabel::ALL).all(|(n, l)| ColorLabel::parse(n) == Some(l)));
    }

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
