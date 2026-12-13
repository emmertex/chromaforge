//! The order of names in lists (collections, folders, keywords, people, metadata values, presets, menus): case and the
//! Latin accents don't count first, so "Óscar" sorts with the O's and not after "Z" (Lightroom Classic sorts by the
//! system's collation, where accents only break ties); then accents and case break ties, so the order is total.

use std::cmp::Ordering;

/// `name` lower-cased with the Latin accents (the Combining Diacritical Marks, U+0300–U+036F) dropped, however it is
/// stored: composed, or decomposed as macOS file names are. Other marks stay (Japanese が and か still differ).
pub fn sort_key(name: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    name.to_lowercase().nfd().filter(|c| !('\u{300}'..='\u{36F}').contains(c)).collect()
}

/// A key for `sort_by_cached_key`: [`sort_key`], then the name itself to break ties.
pub fn name_key(name: &str) -> (String, String) {
    (sort_key(name), name.to_owned())
}

/// Compare two names in list order ([`name_key`]).
pub fn name_order(a: &str, b: &str) -> Ordering {
    sort_key(a).cmp(&sort_key(b)).then_with(|| a.cmp(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(names: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = names.iter().map(|s| s.to_string()).collect();
        v.sort_by(|a, b| name_order(a, b));
        v
    }

    #[test]
    fn accents_sort_with_their_letter() {
        assert_eq!(sorted(&["Tailandia", "Óscar", "Pablo", "Ávila", "Zaragoza", "oso"]), ["Ávila", "Óscar", "oso", "Pablo", "Tailandia", "Zaragoza"]);
        assert_eq!(sorted(&["Ébano", "eco", "Edad"]), ["Ébano", "eco", "Edad"]);
    }

    #[test]
    fn case_and_accents_only_break_ties() {
        assert_eq!(sorted(&["Ávila", "avila", "Avila"]), ["Avila", "avila", "Ávila"]);
        assert_eq!(name_order("Óscar", "Óscar"), Ordering::Equal);
    }

    #[test]
    fn composed_and_decomposed_spellings_sort_together() {
        let decomposed = "O\u{301}scar"; // an O, then a combining acute accent (macOS file names)
        assert_eq!(sort_key(decomposed), sort_key("Óscar"));
        assert_eq!(sorted(&["Tailandia", decomposed, "Pablo"])[0], decomposed);
    }

    #[test]
    fn other_marks_stay() {
        assert_ne!(sort_key("が"), sort_key("か"));
    }
}
