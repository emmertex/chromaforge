//! The question about label names that mean nothing here, its answers, and what becomes of the names.

use lcc_catalog::ColorLabel::{self, Blue, Green, Purple, Red, Yellow};

use super::*;
use crate::import_question::FoundLabel;

/// A catalog with a photo for each of `labels`, as `<name>.lrcat`.
fn labelled(l: &Lib, name: &str, labels: &[&str]) -> PathBuf {
    catalog_with(&l.root, name, labels.len() as i64, |t| label_photos(t, labels))
}

fn colors(s: &Session) -> Vec<Option<ColorLabel>> {
    let mut all: Vec<_> = s.catalog.photos().filter(|p| name(p) != "own.jpg").map(|p| (name(p), p.label)).collect();
    all.sort();
    all.into_iter().map(|(_, l)| l).collect()
}

fn names(s: &Session) -> [Option<&str>; 5] {
    ColorLabel::ALL.map(|l| s.catalog.custom_label_name(l))
}

/// A photo of the user's, so that the library is not empty.
fn add_own(s: &mut Session) {
    let id = s.catalog.alloc_photo_id();
    let p = lcc_catalog::Photo::new(id, Source::File { path: "/mine/own.jpg".into() }, "own.jpg", "JPG", 30, 20, "2026-01-01T00:00:00");
    s.commit("Add", Op::AddPhoto { photo: p.into() }).unwrap();
    s.persist().unwrap();
}

fn set<'a>(s: &'a Session, name: &str) -> Option<[&'a str; 5]> {
    s.label_sets.iter().find(|l| l.name == name).map(|l| l.names.each_ref().map(String::as_str))
}

const MIXED: [&str; 7] = ["To print", "Green", "Client pick", "to PRINT ", "Rot", "", "To print"];

#[test]
fn names_that_mean_nothing_are_asked_about_with_their_photos_and_nothing_is_imported() {
    let mut l = lib("labels-ask");
    let lr = labelled(&l, "Travel 2024", &MIXED);
    let ImportQuestion::Labels { source, names: listed, more_names, more_photos, use_names, set_name } =
        question(import(&mut l.s, &lr, json!({"reviewLabels": true})))
    else {
        panic!("another question")
    };
    let found = |name: &str, photos, color| FoundLabel { name: name.into(), photos, color };
    let want = [found("To print", 3, None), found("Client pick", 1, None), found("Green", 1, Some(Green)), found("Rot", 1, Some(Red))];
    assert_eq!(listed, want);
    assert_eq!((source.as_str(), more_names, more_photos, use_names), (&*lr.to_string_lossy(), 0, 0, true));
    assert_eq!(set_name, "Travel 2024");
    assert_eq!((journal(&l.s), l.s.catalog.photos().count(), names(&l.s), l.s.label_sets.len()), (0, 0, [None; 5], 0));
    // the library's own names are known ones, and then they are not taken over by default
    for (label, name) in [("red", "To print"), ("blue", "client PICK")] {
        l.s.execute("label.setNames", &json!({"names": {label: name}})).unwrap();
    }
    import(&mut l.s, &lr, json!({"reviewLabels": true})).unwrap();
    assert_eq!(colors(&l.s), [Some(Red), Some(Green), Some(Blue), Some(Red), Some(Red), None, Some(Red)]);
}

#[test]
fn nothing_is_asked_when_every_name_is_known_or_nobody_lets_it_ask() {
    let mut l = lib("labels-known");
    let german = labelled(&l, "german", &["Rot", "lila", "Purple", ""]);
    import(&mut l.s, &german, json!({"reviewLabels": true})).unwrap();
    assert_eq!(colors(&l.s), [Some(Red), Some(Purple), Some(Purple), None]);
    let mut l = lib("labels-not-let");
    let mixed = labelled(&l, "mixed", &MIXED);
    let report = import(&mut l.s, &mixed, json!({})).unwrap();
    assert_eq!(colors(&l.s), [None, Some(Green), None, None, Some(Red), None, None]);
    assert_eq!((report["exceptions"].as_u64(), report.get("labelSet")), (Some(4), None), "{report}");
}

#[test]
fn photos_get_the_chosen_colours_and_no_label_is_listed() {
    let mut l = lib("labels-chosen");
    add_own(&mut l.s);
    let lr = labelled(&l, "a", &MIXED);
    // (also a name that was known, in any spelling, and one that the catalog has not)
    let said = json!({"TO PRINT": "red", "green": "blue", "Client pick": null, "Nowhere": "red"});
    let report = import(&mut l.s, &lr, json!({"labelColors": said})).unwrap();
    assert_eq!(colors(&l.s), [Some(Red), Some(Blue), None, Some(Red), Some(Red), None, Some(Red)]);
    let exceptions = std::fs::read_to_string(report["exceptionsFile"].as_str().unwrap()).unwrap();
    assert!(exceptions.contains("Client pick") && !exceptions.contains("To print"), "{exceptions}");
    assert_eq!(report["warnings"].as_array().unwrap().iter().filter(|w| w.as_str().unwrap().contains("nowhere")).count(), 1, "{report}");
    assert_eq!((names(&l.s), l.s.label_sets.len(), report.get("labelNames")), ([None; 5], 0, None), "no name was changed");
}

#[test]
fn the_names_are_saved_and_used_as_was_said() {
    let said = |more: Value| {
        let mut p = json!({"labelColors": {"To print": "red", "Green": "blue"}});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        p
    };
    let used = [Some("To print"), Some("Gelb"), Some("Grün"), Some("Green"), Some("Lila")];
    let all = used.map(Option::unwrap);
    // (an empty library): what was said, the names, the set
    for (n, more, want, saved) in [
        (0, json!({}), used, None),
        (1, json!({"useLabelNames": false}), [None; 5], None),
        (2, json!({"saveLabelSet": " Travel "}), used, Some(all)),
        (3, json!({"saveLabelSet": "Travel", "useLabelNames": false}), [None; 5], Some(all)),
        (4, json!({"labelNames": {"red": "Rot", "purple": "Purple"}}), [Some("Rot"), used[1], used[2], used[3], None], None),
    ] {
        let mut l = lib(&format!("labels-names-{n}"));
        let lr = labelled(&l, "a", &["To print", "To print", "Rot", "Gelb", "Green"]);
        let report = import(&mut l.s, &lr, said(more)).unwrap();
        // ("Rot" and "Gelb" are German for sure, once "Green" is not a colour's English name any more)
        assert_eq!(names(&l.s), want, "{n}");
        assert_eq!(colors(&l.s), [Some(Red), Some(Red), Some(Red), Some(Yellow), Some(Blue)], "{n}");
        assert_eq!((report.get("labelNames").is_some(), report["labelSet"].as_str()), (want != [None; 5], saved.map(|_| "Travel")), "{n}");
        assert_eq!(set(&l.s, "Travel"), saved, "{n}");
    }
    // a library with a photo keeps its names unless it is told to take these ("Green" stays the name of the green label)
    for (take, want) in [(false, [Some("Reject"), None, None, None, None]), (true, [Some("To print"), None, None, None, None])] {
        let mut l = lib(&format!("labels-names-own-{take}"));
        add_own(&mut l.s);
        l.s.execute("label.setNames", &json!({"names": {"red": "Reject"}})).unwrap();
        let lr = labelled(&l, "a", &["To print", "Green"]);
        let use_names = if take { json!({"useLabelNames": true}) } else { json!({}) };
        import(&mut l.s, &lr, said(use_names)).unwrap();
        assert_eq!(names(&l.s), want);
        // and when the import is done the names last
        drop(l.s);
        assert_eq!(names(&open(&l.root)), want);
    }
}

/// What each label goes by: its name, or the English one.
fn shown(s: &Session) -> [String; 5] {
    ColorLabel::ALL.map(|l| s.catalog.label_name(l))
}

#[test]
fn no_two_labels_end_up_with_the_same_name() {
    for (n, photos, said, want, passed) in [
        // (a German name that was given another colour, which the library would have taken on with the others)
        (0, &["Rot", "Gelb"][..], json!({"Rot": "green"}), ["Red", "Gelb", "Rot", "Blau", "Lila"], 0),
        // (an English one, while that colour has no other name: it stays that colour's)
        (1, &["Red"], json!({"Red": "purple"}), ["Red", "Yellow", "Green", "Blue", "Purple"], 1),
        (2, &["Red", "Red", "Client"], json!({"Red": "purple", "Client": "purple"}), ["Red", "Yellow", "Green", "Blue", "Client"], 1),
        // (and not when it has one)
        (3, &["Red", "Client"], json!({"Red": "purple", "Client": "red"}), ["Client", "Yellow", "Green", "Blue", "Red"], 0),
        (4, &["Red", "Blue"], json!({"Red": "blue", "Blue": "red"}), ["Blue", "Yellow", "Green", "Red", "Purple"], 0),
        // (one that gives way opens the next clash)
        (5, &["Red", "Blue"], json!({"Red": "blue", "Blue": "green"}), ["Red", "Yellow", "Green", "Blue", "Purple"], 2),
    ] {
        let mut l = lib(&format!("labels-distinct-{n}"));
        let lr = labelled(&l, "a", photos);
        let report = import(&mut l.s, &lr, json!({"labelColors": said, "saveLabelSet": "Travel"})).unwrap();
        assert_eq!(shown(&l.s), want, "{n}: {report}");
        let set = set(&l.s, "Travel").unwrap();
        let in_set = ColorLabel::ALL.iter().zip(set).map(|(l, name)| if name.is_empty() { format!("{l:?}") } else { name.to_string() });
        assert_eq!(in_set.collect::<Vec<_>>(), want, "{n}");
        let warned = report["warnings"].as_array().unwrap().iter().filter(|w| w.as_str().unwrap().contains("is not kept")).count();
        assert_eq!(warned, passed, "{n}: {report}");
    }
    // the same name picked for two
    let mut l = lib("labels-distinct-picked");
    let lr = labelled(&l, "a", &["Client"]);
    let said = json!({"labelColors": {"Client": "red"}, "labelNames": {"yellow": "client", "blue": "CLIENT"}});
    import(&mut l.s, &lr, said).unwrap();
    assert_eq!(shown(&l.s), ["Red", "client", "Green", "Blue", "Purple"]);
    // a library's own name that another label takes
    let mut l = lib("labels-distinct-own");
    l.s.execute("label.setNames", &json!({"names": {"red": "Client"}})).unwrap();
    let lr = labelled(&l, "a", &["Client"]);
    import(&mut l.s, &lr, json!({"labelColors": {"Client": "blue"}, "useLabelNames": true})).unwrap();
    assert_eq!(shown(&l.s), ["Red", "Yellow", "Green", "Client", "Purple"]);
}

#[test]
fn a_virtual_copy_does_not_take_its_originals_label_when_its_own_means_nothing() {
    for (n, more) in [json!({}), json!({"labelColors": {"Client": null}})].into_iter().enumerate() {
        let mut l = lib(&format!("labels-copy-{n}"));
        let lr = catalog_with(&l.root, "a", 2, |t| {
            label_photos(t, &["Red", "Client"]);
            // (the second image is a virtual copy of the first)
            t[3].rows[1][5] = Field::Integer(1);
            t[3].rows[1][8] = Field::Integer(1);
        });
        import(&mut l.s, &lr, more).unwrap();
        let of = |copy: bool| l.s.catalog.photos().filter(|p| p.copy_of.is_some() == copy).map(|p| p.label).collect::<Vec<_>>();
        assert_eq!((of(false), of(true)), (vec![Some(Red)], vec![None]), "{n}");
    }
}

#[test]
fn an_answer_about_a_name_that_was_listed_is_no_mistake() {
    let mut l = lib("labels-listed");
    let lr = labelled(&l, "a", &["Client"]);
    let report =
        import(&mut l.s, &lr, json!({"reviewLabels": true, "labelColors": {"Client": "red", "Of a file that is left out": "blue"}})).unwrap();
    assert!(!report["warnings"].to_string().contains("no imported photo"), "{report}");
}

#[test]
fn a_label_set_that_is_there_is_replaced_only_when_told_so() {
    let mut l = lib("labels-set");
    let lr = labelled(&l, "a", &["To print"]);
    l.s.execute("label.saveSet", &json!({"name": "Travel"})).unwrap();
    let p = |name: &str, replace: bool| json!({"labelColors": {"To print": "red"}, "saveLabelSet": name, "replaceLabelSet": replace});
    for (name, replace) in [("travel", false), ("Colors", true)] {
        let e = import(&mut l.s, &lr, p(name, replace)).unwrap_err();
        assert!(matches!(&e, EngineError::BadParams { msg, .. } if msg.contains("saveLabelSet")), "{e}");
    }
    assert_eq!((journal(&l.s), set(&l.s, "Travel")), (0, Some([""; 5])));
    import(&mut l.s, &lr, p("Travel", true)).unwrap();
    assert_eq!((l.s.label_sets.len(), set(&l.s, "Travel")), (1, Some(["To print", "", "", "", ""])));
}

#[test]
fn an_import_that_goes_on_uses_the_answers_it_began_with() {
    let mut l = lib("labels-continue");
    add_own(&mut l.s);
    let lr = labelled(&l, "a", &["To print", "Green", "To print", "Green"]);
    let said = json!({"labelColors": {"To print": "red", "Green": null}, "useLabelNames": true});
    crate::lightroom_import::test_support::refuse_image(Some(3));
    let (how, ..) = stopped(import(&mut l.s, &lr, said));
    crate::lightroom_import::test_support::refuse_image(None);
    assert_eq!((how, colors(&l.s)), (StoppedHow::Failed, vec![Some(Red), None]));
    // the same names mean something else in the library now, and it was closed in between
    l.s.execute("label.setNames", &json!({"names": {"red": null, "purple": "To print"}})).unwrap();
    l.s.persist().unwrap();
    drop(l.s);
    l.s = open(&l.root);
    let again = |more: Value| {
        let mut p = json!({"onInterrupted": "continue"});
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        p
    };
    for more in [json!({"labelColors": {}}), json!({"useLabelNames": false}), json!({"saveLabelSet": "x"}), json!({"labelNames": {"red": "x"}})] {
        let e = import(&mut l.s, &lr, again(more.clone())).unwrap_err();
        assert!(matches!(&e, EngineError::BadParams { msg, .. } if msg.contains("labelColors")), "{more}: {e}");
    }
    import(&mut l.s, &lr, again(json!({"reviewLabels": true}))).unwrap();
    assert_eq!(colors(&l.s), [Some(Red), None, Some(Red), None]);
    assert_eq!(names(&l.s)[4], Some("To print"), "the names are not given a second time");
}

#[test]
fn taking_an_import_back_puts_the_names_back_and_a_new_one_finds_the_library_empty_again() {
    let mut l = lib("labels-back");
    let lr = labelled(&l, "a", &["To print", "Rot", "Oops"]);
    let first = labelled(&l, "first", &[""]);
    import(&mut l.s, &first, json!({})).unwrap();
    crate::lightroom_import::test_support::refuse_image(Some(3));
    let first = import(&mut l.s, &lr, json!({"labelColors": {"To print": "blue"}, "useLabelNames": true}));
    crate::lightroom_import::test_support::refuse_image(None);
    let id = id_of(&stopped(first).1);
    assert_eq!(names(&l.s), [Some("Rot"), None, None, Some("To print"), None]);
    // "To print" is a name of the library's only until the import is taken back, so it is asked about
    let again = json!({"onInterrupted": "startOver", "confirmDiscard": true, "reviewLabels": true});
    let ImportQuestion::Labels { names: listed, use_names, .. } = question(import(&mut l.s, &lr, again)) else { panic!("another question") };
    assert_eq!(listed.iter().filter(|n| n.color.is_none()).count(), 2, "{listed:?}");
    assert!(!use_names, "the photo of the first import stays");
    l.s.execute(START_OVER, &json!({"import": id.to_string(), "confirmDiscard": true})).unwrap();
    assert_eq!(names(&l.s), [None; 5]);
}

#[test]
fn what_is_said_about_labels_is_read_strictly() {
    for (bad, names) in [
        (json!({"reviewLabels": "yes"}), "reviewLabels"),
        (json!({"labelColors": ["a"]}), "labelColors"),
        (json!({"labelColors": {"a": 1}}), "labelColors"),
        (json!({"labelColors": {"a": "orange"}}), "orange"),
        (json!({"labelColors": {"To print": "red", "to print ": "blue"}}), "two colours"),
        (json!({"labelNames": {"red": " "}}), "labelNames"),
        (json!({"labelNames": {"orange": "a"}}), "orange"),
        (json!({"saveLabelSet": ""}), "saveLabelSet"),
        (json!({"saveLabelSet": true}), "saveLabelSet"),
        (json!({"replaceLabelSet": 1}), "replaceLabelSet"),
        (json!({"useLabelNames": "no"}), "useLabelNames"),
        (json!({"labelColors": (0..1001).map(|n| (n.to_string(), json!("red"))).collect::<serde_json::Map<_, _>>()}), "at most 1000"),
    ] {
        let e = Request::parse(&with(Path::new("a"), bad.clone())).unwrap_err().to_string();
        assert!(e.contains(names), "{bad}: {e}");
    }
    // an import in one step has none of it, and does not ask
    let (l, mut s) = (lib("labels-one-step"), session());
    let lr = labelled(&l, "a", &["To print"]);
    for key in LABEL_ANSWERS {
        let v = if key == "labelColors" || key == "labelNames" {
            json!({})
        } else if key == "saveLabelSet" {
            json!("x")
        } else {
            json!(true)
        };
        assert!(import(&mut s, &lr, json!({key: v})).unwrap_err().to_string().contains(key), "{key}");
    }
    import(&mut s, &lr, json!({"reviewLabels": true})).unwrap();
}

#[test]
fn the_names_are_asked_about_before_the_library_for_them_is_made() {
    let mut l = lib("labels-before");
    let run = |s: &Session, lr: &Path, more: Value| LabelReview::of(s, &with(lr, more))?.run(&AtomicBool::new(false));
    let mixed = labelled(&l, "mixed", &MIXED);
    let Some(ImportQuestion::Labels { names, use_names: true, .. }) = run(&l.s, &mixed, json!({})).unwrap() else { panic!("no question") };
    assert_eq!((names.len(), names[0].photos), (4, 3));
    let german = labelled(&l, "german", &["Rot", ""]);
    assert_eq!(run(&l.s, &german, json!({})).unwrap(), None);
    let broken = l.root.join("broken.lrcat");
    std::fs::write(&broken, b"no catalog").unwrap();
    assert!(run(&l.s, &broken, json!({})).is_err());
    l.s.execute("label.saveSet", &json!({"name": "Travel"})).unwrap();
    assert!(run(&l.s, &german, json!({"saveLabelSet": "Travel"})).is_err(), "said before anything is made");
}
