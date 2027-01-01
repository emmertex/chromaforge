//! The `missing` filter (issue #2713): the filter bar's Missing files / Present files options, the
//! smart-collection Missing File rule, the tally and the held view follow the files the engine has
//! found gone, found back, or relinked — on a real library in a temporary folder.

use lcc_catalog::{PhotoId, Sort, Source};
use serde_json::json;

use crate::Session;

fn write_png(path: &std::path::Path, seed: u8) {
    let img = lcc_raster::Rgba8::from_fn(12, 10, |x, y| [(x * 13) as u8, (y * 7) as u8, seed, 255]);
    let b = crate::export::encode_image(&img, &crate::export::ExportOptions { format: crate::export::ExportFormat::Png, ..Default::default() })
        .unwrap();
    std::fs::write(path, b).unwrap();
}

/// The id of the photo `name` in the catalog (import order is not catalog order).
fn by_name(s: &Session, name: &str) -> PhotoId {
    s.catalog.photos().find(|p| p.file_name == name).map(|p| p.id).unwrap_or_else(|| panic!("{name} imported"))
}

fn path_of(s: &Session, id: PhotoId) -> String {
    match &s.catalog.photo(id).unwrap().source {
        Source::File { path } => path.clone(),
        other => panic!("a file photo: {other:?}"),
    }
}

#[test]
fn the_missing_filter_follows_files_gone_found_and_relinked() {
    let dir = std::env::temp_dir().join(format!("lc-missing-filter-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = Session::new().with_fs();
    for (i, name) in ["a.png", "b.png", "c.png"].iter().enumerate() {
        write_png(&dir.join(name), (i as u8).wrapping_add(1));
    }
    let paths: Vec<_> = ["a.png", "b.png", "c.png"].iter().map(|n| dir.join(n).to_string_lossy().to_string()).collect();
    s.execute("library.import", &json!({"paths": paths})).unwrap();
    let (a, b, c) = (by_name(&s, "a.png"), by_name(&s, "b.png"), by_name(&s, "c.png"));
    assert!(path_of(&s, a).ends_with("a.png"), "a's file: {}", path_of(&s, a));

    // Missing files: nothing is gone yet, and the tally agrees
    s.execute("library.filter", &json!({"missing": true})).unwrap();
    assert!(s.visible_cloned().is_empty(), "no file has been found gone");
    assert_eq!(s.tally().total, 0, "the filter bar's counts agree with the grid");

    // a's file goes away: the filter finds it with no edit at all
    std::fs::rename(dir.join("a.png"), dir.join("away-a.png")).unwrap();
    assert_eq!(s.visible_cloned(), vec![a], "the file found gone joins the view");
    assert_eq!(s.tally().total, 1);
    assert_eq!(s.execute("library.missing", &json!({})).unwrap().as_array().map(Vec::len), Some(1));

    // Present files: the other two
    s.execute("library.filter", &json!({"missing": false})).unwrap();
    let shown = s.visible_cloned();
    assert_eq!(shown.len(), 2);
    assert!(!shown.contains(&a));
    assert_eq!(s.tally().total, 2);

    // the search box says the same thing
    s.execute("library.filter", &json!({"missing": null, "text": "offline:true"})).unwrap();
    assert_eq!(s.visible_cloned(), vec![a], "offline:true is the Missing files option");
    s.execute("library.filter", &json!({"text": "missing:false"})).unwrap();
    assert_eq!(s.visible_cloned().len(), 2, "missing:false is the Present files option");

    // found back: the file returns and leaves the held Missing files view
    s.execute("library.filter", &json!({"missing": true, "text": ""})).unwrap();
    assert_eq!(s.visible_cloned(), vec![a]);
    std::fs::rename(dir.join("away-a.png"), dir.join("a.png")).unwrap();
    assert!(s.visible_cloned().is_empty(), "a file found back leaves the held view");

    // relinked: b's file is elsewhere now and the photo is pointed at it
    std::fs::rename(dir.join("b.png"), dir.join("relocated-b.png")).unwrap();
    assert_eq!(s.visible_cloned(), vec![b]);
    s.execute("photo.relink", &json!({"id": b.0, "path": dir.join("relocated-b.png").to_string_lossy()})).unwrap();
    assert!(s.visible_cloned().is_empty(), "a relinked file is present again");
    assert_eq!(s.execute("library.missing", &json!({})).unwrap().as_array().map(Vec::len), Some(0));

    // a smart collection of missing files: its count and its held view follow the gone set
    s.execute("library.filter", &json!({"missing": null})).unwrap();
    let r = s
        .execute(
            "album.createSmart",
            &json!({"name": "Gone files", "rules": {"ruleSet": {"match": "all", "rules": [{"field": "missingFile", "op": "is", "value": true}]}}}),
        )
        .unwrap();
    let album = r["id"].as_u64().unwrap();
    assert_eq!(r["count"].as_u64(), Some(0));
    let count = |s: &mut Session, album: u64| {
        // albums.list syncs the missing list first (a smart collection's rules are counted there)
        let albums = s.execute("albums.list", &json!({})).unwrap();
        albums.as_array().and_then(|a| a.iter().find(|x| x["id"].as_u64() == Some(album))).and_then(|x| x["count"].as_u64())
    };
    std::fs::rename(dir.join("c.png"), dir.join("away-c.png")).unwrap();
    assert_eq!(count(&mut s, album), Some(1), "the collection counts the file found gone");
    s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
    assert_eq!(s.visible_cloned(), vec![c]);
    std::fs::rename(dir.join("away-c.png"), dir.join("c.png")).unwrap();
    assert!(s.visible_cloned().is_empty(), "the file found back leaves the smart collection's held view");
    assert_eq!(count(&mut s, album), Some(0));

    // the chip names the filter as the filter bar does, and clearing it clears the option
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    s.execute("library.filter", &json!({"missing": true})).unwrap();
    let chips = crate::filter_chips(&s.filter, &s.catalog);
    assert!(chips.iter().any(|ch| ch.label == "Missing files"), "chips: {:?}", chips.iter().map(|ch| &ch.label).collect::<Vec<_>>());
    assert_eq!(s.visible_cloned().len(), 0, "nothing is gone now");
    s.execute("library.filter", &json!({"missing": null})).unwrap();
    assert_eq!(s.visible_cloned().len(), 3, "cleared: every photo again");

    let _ = std::fs::remove_dir_all(&dir);
}

/// Review of 0266c51: People counts must intersect the Missing Photos source with the Files
/// picker exactly as the grid does. `people_filter` used to force "missing" for that source
/// even when the picker said Present files, counting the gone photo where the grid showed
/// nothing. With both present and missing photos in the library, every combination agrees.
#[test]
fn people_and_tally_agree_with_the_grid_on_missing_photos_and_present_files() {
    let dir = std::env::temp_dir().join(format!("lc-missing-people-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = Session::new().with_fs();
    for (i, name) in ["a.png", "b.png", "c.png"].iter().enumerate() {
        write_png(&dir.join(name), (i as u8).wrapping_add(1));
    }
    let paths: Vec<_> = ["a.png", "b.png", "c.png"].iter().map(|n| dir.join(n).to_string_lossy().to_string()).collect();
    s.execute("library.import", &json!({"paths": paths})).unwrap();
    let a = by_name(&s, "a.png");
    // both kinds in the library: a's file is gone, b's and c's are there
    std::fs::rename(dir.join("a.png"), dir.join("away-a.png")).unwrap();
    let people = |s: &Session| s.catalog.query(&s.people_filter(), &Sort::default());

    // Missing Photos + Present files: the grid's intersection is empty, and People counts it
    s.execute("library.source", &json!({"kind": "missing"})).unwrap();
    s.execute("library.filter", &json!({"missing": false})).unwrap();
    assert!(s.visible_cloned().is_empty(), "the grid shows nothing: missing and present at once");
    assert!(people(&s).is_empty(), "People counts the same empty intersection");
    assert_eq!(s.tally().total, 0, "and so does the filter bar");

    // Missing Photos + Missing files, and with no picker choice: the gone photo
    s.execute("library.filter", &json!({"missing": true})).unwrap();
    assert_eq!(s.visible_cloned(), vec![a]);
    assert_eq!(people(&s), vec![a]);
    s.execute("library.filter", &json!({"missing": null})).unwrap();
    assert_eq!(people(&s), vec![a], "the picker off leaves the source's own question");

    // Present files away from Missing Photos: the photos that are there, grid and People alike
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    s.execute("library.filter", &json!({"missing": false})).unwrap();
    assert_eq!(s.visible_cloned().len(), 2);
    assert_eq!(people(&s).len(), 2);
    assert!(!people(&s).contains(&a));
    assert_eq!(s.tally().total, 2);

    let _ = std::fs::remove_dir_all(&dir);
}
