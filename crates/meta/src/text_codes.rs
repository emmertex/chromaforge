//! What every place that fills text codes (`{title}`, `{date}`…) has to agree on and sits too low to take from
//! `lcc_layout::tokens`, where the codes themselves are: the rules a saved setting follows, and the month names.

use serde::{Deserialize, Serialize};

/// The month names `{date:%B}` writes (and `%b` their first three letters), in text codes and file names alike:
/// English in every interface language, so that folder names stay put and a caption says what a file name says.
pub const MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// Which rules the text codes of a saved setting follow (a print or book, a web gallery, a slideshow). What was saved
/// before this was recorded has none, and keeps the [`TextCodes::EARLIER`] rules so that it says what it said;
/// what is made now takes the [`TextCodes::CURRENT`] ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TextCodes(pub u32);

impl TextCodes {
    pub const EARLIER: TextCodes = TextCodes(1);
    pub const CURRENT: TextCodes = TextCodes(2);

    /// For `#[serde(default = …)]`: what a stored setting without the number follows.
    pub fn earlier() -> TextCodes {
        TextCodes::EARLIER
    }

    /// A number from a newer build counts as the current rules.
    pub fn is_current(self) -> bool {
        self.0 >= TextCodes::CURRENT.0
    }

    pub fn of(current: bool) -> TextCodes {
        if current { TextCodes::CURRENT } else { TextCodes::EARLIER }
    }
}

impl Default for TextCodes {
    fn default() -> Self {
        TextCodes::CURRENT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rules_number_splits_at_the_current_one() {
        for (n, current) in [(0, false), (1, false), (2, true), (3, true), (u32::MAX, true)] {
            assert_eq!(TextCodes(n).is_current(), current, "{n}");
        }
        assert_eq!((TextCodes::default(), TextCodes::earlier()), (TextCodes::CURRENT, TextCodes::EARLIER));
        assert_eq!((TextCodes::of(true), TextCodes::of(false)), (TextCodes::CURRENT, TextCodes::EARLIER));
    }
}
