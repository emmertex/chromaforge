//! Who wrote a file, as its `Software` tag says.

/// Words in a `Software` tag that mark Adobe's software (Lightroom, Camera Raw, the DNG Converter,
/// Photoshop), compared without case. The one list: Update DNG refuses such files
/// ([`crate::dngupdate`]), and the camera database never takes one as a source (`lcc-camdb`).
pub const ADOBE_WORDS: &[&str] = &["adobe", "lightroom", "camera raw", "dng converter", "photoshop"];

/// The word of [`ADOBE_WORDS`] that `software` contains (without case), if any.
pub fn adobe_word(software: &str) -> Option<&'static str> {
    let lower = software.to_lowercase();
    ADOBE_WORDS.iter().copied().find(|w| lower.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adobes_names_are_found_without_case_and_others_are_not() {
        for (s, word) in [
            ("Adobe Photoshop Lightroom Classic 13.0 (Macintosh)", "adobe"),
            ("Lightroom 6.14", "lightroom"),
            ("Camera Raw 16.0", "camera raw"),
            ("DNG Converter 15.2", "dng converter"),
            ("PHOTOSHOP 25", "photoshop"),
        ] {
            assert_eq!(adobe_word(s), Some(word), "{s}");
        }
        for s in ["", "Ver.1.00", "LEICA Q2 1.0", "darktable 4.6", "Camera", "RAW converter"] {
            assert_eq!(adobe_word(s), None, "{s}");
        }
    }
}
