//! The text of a `.cube` LUT file's `TITLE` line, which every writer of one shares (FX-196).
//!
//! A `.cube` file is read line by line, so a title holding a line break would end its `TITLE` line early and the rest
//! would be read as lines of the file itself: an injected `DOMAIN_MAX` changes how the look applies with no error, an
//! injected size or data line makes the file refused. Titles come from file names (a Unix name may hold a newline),
//! from users and from other apps' files, so a writer never puts one on its line as it is: it goes through
//! [`title_text`].

/// A title as it may stand between the quotes of a `TITLE "…"` line, or `None` when nothing is left of it.
///
/// - Every control character (`\n`, `\r`, tab, NUL, the C1 controls, …) and the Unicode line and paragraph separators
///   (U+2028, U+2029) become a space, so that no reader, whatever it counts as a line break, sees a second line.
/// - Double quotes are removed (the line is quoted, and the format has no escape for one).
/// - Runs of white space collapse to one space and the ends are trimmed.
pub fn title_text(title: &str) -> Option<String> {
    let mapped: String =
        title.chars().filter(|&c| c != '"').map(|c| if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') { ' ' } else { c }).collect();
    let clean = mapped.split_whitespace().collect::<Vec<_>>().join(" ");
    (!clean.is_empty()).then_some(clean)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_breaks_and_other_controls_become_one_space() {
        assert_eq!(title_text("a\nb").as_deref(), Some("a b"));
        assert_eq!(title_text("a\rb").as_deref(), Some("a b"));
        assert_eq!(title_text("a\r\nb").as_deref(), Some("a b"), "a Windows line break is one space");
        assert_eq!(title_text("a\n\n\rb").as_deref(), Some("a b"));
        assert_eq!(title_text("a\tb\0c\u{85}d\u{b}e\u{c}f").as_deref(), Some("a b c d e f"));
        assert_eq!(title_text("a\u{2028}b\u{2029}c").as_deref(), Some("a b c"), "separators other readers split lines on");
    }

    #[test]
    fn an_injected_keyword_line_stays_inside_the_title() {
        let t = title_text("x\nDOMAIN_MAX 8 8 8\nLUT_3D_SIZE 2").unwrap();
        assert!(!t.contains(['\n', '\r']), "{t:?}");
        assert_eq!(t, "x DOMAIN_MAX 8 8 8 LUT_3D_SIZE 2");
    }

    #[test]
    fn quotes_are_removed() {
        assert_eq!(title_text("My \"Cam\"\n").as_deref(), Some("My Cam"));
        assert_eq!(title_text("\"").as_deref(), None);
        assert_eq!(title_text("a\"\nb").as_deref(), Some("a b"));
    }

    #[test]
    fn a_title_of_nothing_but_such_characters_is_none() {
        for t in ["", " ", "\n", "\r\n", "\"\"", " \t\n\r\"\u{2028}\0 ", "\u{a0}"] {
            assert_eq!(title_text(t), None, "{t:?}");
        }
    }

    #[test]
    fn an_ordinary_title_is_kept_and_trimmed() {
        assert_eq!(title_text("Warm look: IMG_0001.CR3").as_deref(), Some("Warm look: IMG_0001.CR3"));
        assert_eq!(title_text("  Warm   fade \u{e9}\u{4e2d}").as_deref(), Some("Warm fade \u{e9}\u{4e2d}"));
        assert_eq!(title_text("it's").as_deref(), Some("it's"), "single quotes are fine");
    }
}
