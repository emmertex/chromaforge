use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[path = "i18n_scan_core.rs"]
mod shared;

pub use self::shared::{Source, tr_format_messages};
use self::shared::{args, kept_texts, literal_arg, literal_args, looks_like_an_id, module_of};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

pub fn sources() -> Vec<Source> {
    shared::ui_sources(&repo()).unwrap()
}

pub fn translated_texts() -> BTreeMap<String, BTreeSet<String>> {
    let mut found = shared::translated_texts(&sources(), &shared::other_crates(&repo()).unwrap());
    // the words of the masks' names come from the develop crate's table, through the Masking panel's `tr`
    // (`component_label`): no literal of the UI's own to find them by
    for word in lcc_develop::recipe::SHAPE_WORDS {
        found.entry((*word).to_string()).or_default().insert("lcc-develop recipe::SHAPE_WORDS".to_string());
    }
    found
}

#[test]
fn the_scan_reads_marked_texts_and_activity_rows() {
    let code = r#"const A: &str = lcc_brand::msgid("Marked"); s.activity.start("kind", "Row label", c); g.detail("Row detail");
        s.activity.start_child(1, "kind", "Child label", c); g.detail(&name); thread.start("kind", "Not a row")"#;
    let found = kept_texts(&[Source { file: "x.rs".into(), code: code.into() }]);
    let found: Vec<&str> = found.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(found, ["Marked", "Row label", "Row detail", "Child label"]);
    assert!(translated_texts().contains_key("Subject and Background masks"), "a text another crate marked");
}

#[test]
fn the_scan_reads_calls_helpers_and_buttons() {
    assert_eq!(args(r#""a, b", (1, 2), ',' ) tail"#), vec![r#""a, b""#, " (1, 2)", " ',' "]);
    assert_eq!(literal_arg(r#" Some("Zoom \u{2192} In") "#).as_deref(), Some("Zoom → In"));
    assert_eq!(literal_arg(r#""a" + b"#), None, "only a whole literal is a message");
    assert_eq!(literal_args(r#" if z { "Zoom In" } else { "Zoom Out" }"#), vec!["Zoom In", "Zoom Out"]);
    assert_eq!(literal_args(r#" if n == 1 { "{n} photo" } else { "{n} photos" }"#), vec!["{n} photo", "{n} photos"]);
    assert!(literal_args(r#"&f("{n} file{}", if n == 1 { "" } else { "s" })"#).is_empty(), "a branch inside another call isn't the argument");
    assert_eq!(module_of("panels/mod.rs"), vec!["panels"]);
    assert_eq!(module_of("panels/settings.rs"), vec!["panels", "settings"]);
    let texts = translated_texts();

    for (text, why) in [("Install from File…", "crate Button"), ("Map Style", "access helper"), ("No horizon or vertical lines to level by", "tr")]
    {
        assert!(texts.contains_key(text), "{why}: {text:?} not found");
    }

    let (text, file) = ("Immich: {}", "panels/connections.rs");
    assert!(texts.get(text).is_some_and(|files| files.contains(file)), "trf! in {file}: {text:?} not found");

    assert!(!texts.contains_key("previousExport"), "a path call resolves to its own module's helper");

    // a label that is one word and a colon is text to translate; ids, paths and file names are not
    assert!(!looks_like_an_id("WB:") && !looks_like_an_id("Done.") && !looks_like_an_id("Wi-Fi:"));
    assert!(looks_like_an_id("view.photoGrid") && looks_like_an_id("a/b") && looks_like_an_id("tab:edit") && looks_like_an_id("photo.jpg"));
    assert!(looks_like_an_id("a.b:") && !looks_like_an_id("Two words: here"));
    for (text, why) in [("WB:", "a colon label"), ("Natural Ground", "a develop shape word")] {
        assert!(texts.contains_key(text), "{why}: {text:?} not found");
    }
}
