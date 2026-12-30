//! Error messages with values in them, kept as template and values so that a frontend can show them in its own
//! language. The message itself stays an English `String`, as agents and scripts read it; [`recall`] gives back what
//! it was made from. Only the latest [`KEPT`] are remembered: an older one is shown in English.

use std::collections::{HashMap, VecDeque};
use std::fmt::Display;
use std::sync::{LazyLock, Mutex, PoisonError};

/// Messages remembered.
pub const KEPT: usize = 4096;
/// A longer message is not remembered (bytes).
const LONGEST: usize = 2 * 1024;

/// What a message was made from: the template as written, with `{key}` where each value goes, and the values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Said {
    pub template: &'static str,
    pub values: Vec<(&'static str, String)>,
}

#[derive(Default)]
struct Book {
    by_text: HashMap<String, Said>,
    oldest: VecDeque<String>,
}

static BOOK: LazyLock<Mutex<Book>> = LazyLock::new(Mutex::default);

/// `template` (marked with `lcc_brand::msgid`, so that every language has it) with `values` put in, remembered.
pub fn message(template: &'static str, values: &[(&'static str, &dyn Display)]) -> String {
    let values: Vec<(&'static str, String)> = values.iter().map(|(key, value)| (*key, value.to_string())).collect();
    let text = crate::activity::fill(&lcc_brand::fill(template), &values);
    if text.len() <= LONGEST {
        let mut book = BOOK.lock().unwrap_or_else(PoisonError::into_inner);
        // one said again is the latest again
        if book.by_text.insert(text.clone(), Said { template, values }).is_some() {
            book.oldest.retain(|old| *old != text);
        }
        book.oldest.push_back(text.clone());
        while book.oldest.len() > KEPT {
            if let Some(old) = book.oldest.pop_front() {
                book.by_text.remove(&old);
            }
        }
    }
    text
}

/// What `text` was made from, when [`message`] made it and it is still remembered.
pub fn recall(text: &str) -> Option<Said> {
    BOOK.lock().unwrap_or_else(PoisonError::into_inner).by_text.get(text).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEMPLATE: &str = "said test {name} of {n}";

    #[test]
    fn a_message_is_english_and_remembers_what_it_was_made_from() {
        let text = message(TEMPLATE, &[("name", &"a {n}\n.jpg"), ("n", &3)]);
        assert_eq!(text, "said test a {n}\n.jpg of 3", "a value is put in as written");
        let said = recall(&text).expect("remembered");
        assert_eq!(said.template, TEMPLATE);
        assert_eq!(said.values, [("name", "a {n}\n.jpg".to_string()), ("n", "3".to_string())]);
        assert_eq!(recall("said test nobody said this"), None);
    }

    #[test]
    fn only_the_latest_messages_are_kept() {
        let first = message(TEMPLATE, &[("name", &"first of many"), ("n", &0)]);
        for n in 0..KEPT {
            message(TEMPLATE, &[("name", &"filler"), ("n", &n)]);
        }
        assert_eq!(recall(&first), None);
        let long = "x".repeat(LONGEST);
        assert_eq!(recall(&message(TEMPLATE, &[("name", &long), ("n", &1)])), None);
    }
}
