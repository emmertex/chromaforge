//! What a manifest's ids and display text may hold.

/// The Unicode format characters (general category Cf, Unicode 15.1). Most draw nothing, and the bidi
/// controls among them (U+061C, U+200E-200F, U+202A-202E, U+2066-2069) reorder surrounding text.
const FORMAT: &[(char, char)] = &[
    ('\u{AD}', '\u{AD}'),
    ('\u{600}', '\u{605}'),
    ('\u{61C}', '\u{61C}'),
    ('\u{6DD}', '\u{6DD}'),
    ('\u{70F}', '\u{70F}'),
    ('\u{890}', '\u{891}'),
    ('\u{8E2}', '\u{8E2}'),
    ('\u{180E}', '\u{180E}'),
    ('\u{200B}', '\u{200F}'),
    ('\u{202A}', '\u{202E}'),
    ('\u{2060}', '\u{2064}'),
    ('\u{2066}', '\u{206F}'),
    ('\u{FEFF}', '\u{FEFF}'),
    ('\u{FFF9}', '\u{FFFB}'),
    ('\u{110BD}', '\u{110BD}'),
    ('\u{110CD}', '\u{110CD}'),
    ('\u{13430}', '\u{1343F}'),
    ('\u{1BCA0}', '\u{1BCA3}'),
    ('\u{1D173}', '\u{1D17A}'),
    ('\u{E0001}', '\u{E0001}'),
    ('\u{E0020}', '\u{E007F}'),
];

/// Default-ignorable characters outside Cf (fillers, variation selectors): allowed in a name, but
/// they draw nothing on their own.
const BLANK: &[(char, char)] = &[
    ('\u{34F}', '\u{34F}'),
    ('\u{115F}', '\u{1160}'),
    ('\u{17B4}', '\u{17B5}'),
    ('\u{180B}', '\u{180D}'),
    ('\u{180F}', '\u{180F}'),
    ('\u{3164}', '\u{3164}'),
    ('\u{FE00}', '\u{FE0F}'),
    ('\u{FFA0}', '\u{FFA0}'),
    ('\u{E0100}', '\u{E01EF}'),
];

fn in_ranges(c: char, ranges: &[(char, char)]) -> bool {
    ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&c))
}

/// A character a link, a licence or another one-line value must not carry: a control character, a
/// line or paragraph separator, or an invisible one that changes how the text reads (bidi overrides
/// and isolates: `U+202E` shows `txt.exe` as `exe.txt`; zero-width characters; tag characters).
pub fn hidden(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{2065}') || in_ranges(c, FORMAT)
}

/// A character a name or label must not carry: as [`hidden`], but the zero-width non-joiner and
/// joiner stay allowed: Persian, Indic scripts and emoji sequences need them, and they cannot reorder
/// text.
pub fn hidden_in_label(c: char) -> bool {
    hidden(c) && !matches!(c, '\u{200C}' | '\u{200D}')
}

/// A character that draws something on its own.
pub fn visible(c: char) -> bool {
    !c.is_whitespace() && !hidden(c) && !in_ranges(c, BLANK)
}

/// Text that shows as it reads: nothing [`hidden_in_label`], and at least one [`visible`] character.
pub fn shows_cleanly(text: &str) -> bool {
    !text.chars().any(hidden_in_label) && text.chars().any(visible)
}

/// [`shows_cleanly`] in at most `max_chars` characters.
pub fn printable(text: &str, max_chars: usize) -> bool {
    text.chars().count() <= max_chars && shows_cleanly(text)
}

/// `[A-Za-z0-9._-]{1,64}`.
pub fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// A parameter name as a label: words split at `_`, `-`, spaces and lower→upper case changes, the
/// first capitalised.
pub fn humanise(key: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in key.chars() {
        if matches!(c, '_' | '-' | ' ') {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if c.is_uppercase() && prev_lower && !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
        cur.push(c);
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    let mut out = String::new();
    for (i, w) in words.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        // keep acronyms (`ISO`); lower-case the rest after the first word
        let lowered = if w.chars().all(|c| !c.is_lowercase()) && w.chars().count() > 1 { w.clone() } else { w.to_lowercase() };
        if i == 0 {
            let mut cs = lowered.chars();
            if let Some(f) = cs.next() {
                out.extend(f.to_uppercase());
                out.push_str(cs.as_str());
            }
        } else {
            out.push_str(&lowered);
        }
    }
    if out.is_empty() { key.to_string() } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_take_joiners_and_links_do_not() {
        for c in ['\u{200C}', '\u{200D}'] {
            assert!(hidden(c) && !hidden_in_label(c), "{c:?}");
        }
        for c in [
            '\u{0}',
            '\n',
            '\u{AD}',
            '\u{61C}',
            '\u{180E}',
            '\u{200B}',
            '\u{200E}',
            '\u{202E}',
            '\u{2028}',
            '\u{2029}',
            '\u{2065}',
            '\u{206A}',
            '\u{FFF9}',
            '\u{E0041}',
        ] {
            assert!(hidden(c) && hidden_in_label(c), "{c:?}");
        }
        for c in ['a', ' ', 'é', '色', '\u{FE0F}', '\u{3164}'] {
            assert!(!hidden(c), "{c:?}");
        }
    }

    #[test]
    fn printable_text_is_counted_in_characters_and_must_draw_something() {
        assert!(printable(&"é".repeat(64), 64));
        assert!(!printable(&"é".repeat(65), 64));
        for bad in ["", " ", "\u{200D}", "\u{3164}\u{FE0F}", "a\u{2028}b"] {
            assert!(!printable(bad, 64), "{bad:?}");
        }
        assert!(shows_cleanly(&"x".repeat(10_000)), "no length limit of its own");
    }

    #[test]
    fn ids_are_one_to_64_of_a_small_set() {
        assert!(!valid_id(""));
        assert!(valid_id("a") && valid_id(&"a".repeat(64)) && valid_id("org.example-x_1"));
        assert!(!valid_id(&"a".repeat(65)));
        for bad in ["a b", "a/b", "é", "a\n"] {
            assert!(!valid_id(bad), "{bad:?}");
        }
    }

    #[test]
    fn keys_become_labels() {
        for (key, label) in [
            ("temp", "Temp"),
            ("dynamic_range", "Dynamic range"),
            ("dynamicRange", "Dynamic range"),
            ("ISO_boost", "ISO boost"),
            ("a-b c", "A b c"),
            ("_", "_"),
            ("", ""),
        ] {
            assert_eq!(humanise(key), label, "{key:?}");
        }
    }
}
