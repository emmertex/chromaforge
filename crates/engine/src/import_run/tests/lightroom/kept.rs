//! What importing a catalog again leaves of what the library says of a photo, and what it repairs.

use lcc_catalog::{ColorLabel, MediaKind};

use super::*;

const PACKET: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:photoshop="http://ns.adobe.com/photoshop/1.0/" xmlns:exif="http://ns.adobe.com/exif/1.0/" photoshop:City="Theirs" photoshop:Headline="Their headline" photoshop:Country="Theirland" exif:GPSLatitude="51,30.0N" exif:GPSLongitude="0,7.0W"/></rdf:RDF></x:xmpmeta>"#;

/// Photo 1 of a catalog that says something of every part of a description.
fn described() -> CatalogImport {
    let mut data = masters(1..=1);
    let p = &mut data.photos[0];
    p.xmp = PACKET.into();
    p.rights = CatalogRights { copyright: "Their (c)".into(), creator: "Them".into() };
    p.image.insert("copyName".into(), json!("Their name"));
    data
}

/// Change the library's record of the photo at `path`.
fn edit(s: &mut Session, path: &str, change: impl FnOnce(&mut Photo)) {
    let id = at_path(s, path)[0];
    let mut p = (**s.catalog.photo(id).unwrap()).clone();
    change(&mut p);
    s.commit("Edit", s.catalog.replace_photo_ops(p).unwrap()).unwrap();
    s.persist().unwrap();
}

/// Both importers, on a library that holds the same records.
fn imported_again(s: &mut Session, data: &CatalogImport, update_existing: bool) -> [Photo; 2] {
    let mut t = twin(s);
    import(s, data, update_existing);
    in_one_step(&mut t, data, update_existing, &mut ImportIndex::default());
    [s, &mut t].map(|s| (**s.catalog.photo(at_path(s, "/lr/0001.jpg")[0]).unwrap()).clone())
}

#[test]
fn with_update_existing_off_what_the_library_says_of_a_photo_stays_and_what_it_leaves_empty_is_filled() {
    let (_dir, mut s) = on_disk("kept-description");
    import(&mut s, &masters(1..=1), false);
    edit(&mut s, "/lr/0001.jpg", |p| {
        p.meta.city = "Mine".into();
        p.meta.copyright = "My (c)".into();
        p.meta.creator = "Me".into();
        p.meta.gps = Some((1.0, 2.0));
        p.captured = Some("2001-02-03T04:05:06".into());
        p.copy_name = Some("My name".into());
    });
    for after in imported_again(&mut s, &described(), false) {
        let m = &after.meta;
        assert_eq!((m.city.as_str(), m.copyright.as_str(), m.creator.as_str()), ("Mine", "My (c)", "Me"));
        assert_eq!((m.gps, after.captured.as_deref(), after.copy_name.as_deref()), (Some((1.0, 2.0)), Some("2001-02-03T04:05:06"), Some("My name")));
        // (nothing said these yet)
        assert_eq!((m.headline.as_str(), m.country.as_str()), ("Their headline", "Theirland"));
    }
}

#[test]
fn with_update_existing_on_what_the_catalog_says_of_a_photo_replaces_the_library_s() {
    let (_dir, mut s) = on_disk("replaced-description");
    import(&mut s, &masters(1..=1), false);
    edit(&mut s, "/lr/0001.jpg", |p| {
        p.meta.city = "Mine".into();
        p.meta.copyright = "My (c)".into();
        p.copy_name = Some("My name".into());
    });
    for after in imported_again(&mut s, &described(), true) {
        assert_eq!(
            (after.meta.city.as_str(), after.meta.copyright.as_str(), after.copy_name.as_deref()),
            ("Theirs", "Their (c)", Some("Their name"))
        );
    }
}

#[test]
fn a_position_that_was_taken_away_in_the_library_does_not_come_back() {
    let (_dir, mut s) = on_disk("cleared-position");
    import(&mut s, &masters(1..=1), false);
    edit(&mut s, "/lr/0001.jpg", |p| p.meta.gps_removed = Some((51.5, -7.0 / 60.0)));
    for after in imported_again(&mut s, &described(), false) {
        assert_eq!(after.meta.gps, None);
    }
}

#[test]
fn a_video_stored_as_a_still_is_a_video_after_importing_again() {
    let (_dir, mut s) = on_disk("kind-repair");
    let mut data = masters(1..=1);
    data.photos[0].image.insert("fileFormat".into(), json!("VIDEO"));
    import(&mut s, &data, false);
    // as a release without the classification stored it
    edit(&mut s, "/lr/0001.jpg", |p| p.kind = MediaKind::Image);
    for after in imported_again(&mut s, &data, false) {
        assert_eq!(after.kind, MediaKind::Video);
    }
}

#[test]
fn a_label_name_that_means_nothing_here_leaves_the_label_and_is_listed() {
    let (_dir, mut s) = on_disk("foreign-label");
    import(&mut s, &masters(1..=1), false);
    edit(&mut s, "/lr/0001.jpg", |p| p.label = Some(ColorLabel::Red));
    let labelled = |name: &str| {
        let mut data = masters(1..=1);
        data.photos[0].image.insert("colorLabels".into(), json!(name));
        data
    };
    for after in imported_again(&mut s, &labelled("Approved"), true) {
        assert_eq!(after.label, Some(ColorLabel::Red));
    }
    // a name that is one, in any case, and no name at all, are what the catalog says
    for after in imported_again(&mut s, &labelled("green"), true) {
        assert_eq!(after.label, Some(ColorLabel::Green));
    }
    for after in imported_again(&mut s, &labelled(""), true) {
        assert_eq!(after.label, None);
    }
}

#[test]
fn a_new_photo_with_a_label_name_that_means_nothing_here_has_none_and_is_listed() {
    let (_dir, mut s) = on_disk("foreign-label-new");
    let mut data = masters(1..=1);
    data.photos[0].image.insert("colorLabels".into(), json!("Approved"));
    let ended = import(&mut s, &data, false);
    assert_eq!(s.catalog.photo(at_path(&s, "/lr/0001.jpg")[0]).unwrap().label, None);
    let all = lines(&s, ended.import);
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0]["kind"], json!(ExceptionKind::LabelNotImported));
    assert!(all[0]["reason"].as_str().unwrap().contains("“Approved”"), "{all:?}");
}

/// Lightroom keeps a label as the name its label set gives it, which is in the language it ran in.
#[test]
fn lightrooms_default_label_names_in_other_languages_import_as_their_colours() {
    use ColorLabel::{Blue, Green, Purple, Red, Yellow};
    let cases = [
        ("Rot", Red),
        ("Gelb", Yellow),
        ("Grün", Green),
        // the same name with the accent as a separate character
        ("Gru\u{308}n", Green),
        ("Blau", Blue),
        ("Lila", Purple),
        (" lila ", Purple),
        ("Rouge", Red),
        ("イエロー", Yellow),
        ("자주", Purple),
        ("Фиолетовый", Purple),
    ];
    let (_dir, mut s) = on_disk("localized-labels");
    let data = catalog_of((1..).zip(cases).map(|(id, _)| plain(id, 0, 0)).collect());
    let mut data = data;
    for (photo, (name, _)) in data.photos.iter_mut().zip(cases) {
        photo.image.insert("colorLabels".into(), json!(name));
    }
    let ended = import(&mut s, &data, false);
    for (n, (name, colour)) in (1..).zip(cases) {
        assert_eq!(s.catalog.photo(at_path(&s, &format!("/lr/{n:04}.jpg"))[0]).unwrap().label, Some(colour), "{name}");
    }
    assert!(lines(&s, ended.import).is_empty(), "every name was understood");
}

#[test]
fn a_rating_outside_none_to_five_is_held_to_it() {
    let (_dir, mut s) = on_disk("rating-bounds");
    let data = catalog_of([-1, 0, 5, 6].into_iter().zip(1..).map(|(rating, id)| plain(id, 0, rating)).collect());
    import(&mut s, &data, false);
    let kept: Vec<u8> = (1..=4).map(|n| s.catalog.photo(at_path(&s, &format!("/lr/{n:04}.jpg"))[0]).unwrap().rating).collect();
    assert_eq!(kept, [0, 0, 5, 5]);
}

#[test]
fn a_raw_of_any_extension_that_a_raw_can_have_is_one_before_its_file_is_read() {
    let (_dir, mut s) = on_disk("raw-names");
    let names =
        [("IIQ", "a.iiq", MediaKind::Raw), ("3FR", "b.3fr", MediaKind::Raw), ("RAW", "c.fff", MediaKind::Raw), ("TIFF", "d.tif", MediaKind::Image)];
    let data = catalog_of(
        names
            .iter()
            .zip(1..)
            .map(|((format, name, _), id)| {
                let mut p = plain(id, 0, 0);
                p.path = format!("/lr/{name}");
                p.image.insert("fileFormat".into(), json!(format));
                p
            })
            .collect(),
    );
    import(&mut s, &data, false);
    for (_, name, kind) in names {
        assert_eq!(s.catalog.photo(at_path(&s, &format!("/lr/{name}"))[0]).unwrap().kind, kind, "{name}");
    }
}

#[test]
fn a_setting_with_no_counterpart_that_only_history_or_a_snapshot_has_is_counted_once_for_the_photo() {
    let (_dir, mut s) = on_disk("unknown-in-steps");
    let mut data = masters(1..=3);
    let with = |name: &str| row(json!({"id_local": 1, "name": "x", "dateCreated": 1.0, "text": format!("s = {{ {name} = 3 }}")}));
    for p in &mut data.photos {
        p.history.clear();
    }
    data.photos[0].history = vec![with("OnlyInHistory"), with("OnlyInHistory")];
    data.photos[1].snapshots = vec![with("OnlyInASnapshot")];
    data.photos[2].settings = "s = { Everywhere = 1 }".into();
    data.photos[2].history = vec![with("Everywhere")];
    let ended = import(&mut s, &data, false);
    let mut counted: Vec<(String, u64)> = lines(&s, ended.import)
        .iter()
        .filter(|l| l["type"] == "counter")
        .map(|l| (l["field"].as_str().unwrap().to_string(), l["count"].as_u64().unwrap()))
        .collect();
    counted.sort();
    assert_eq!(counted, [("Everywhere".to_string(), 1), ("OnlyInASnapshot".to_string(), 1), ("OnlyInHistory".to_string(), 1)]);
}

/// Lightroom leaves a slider that is at zero out of a settings table: a virtual copy does not take its master's value for it,
/// and a photo's settings, History steps and snapshots do not take the cached packet's.
#[test]
fn a_slider_that_a_settings_table_leaves_out_is_zero() {
    let stale = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Dehaze="+15" crs:Vibrance="+40"/></rdf:RDF></x:xmpmeta>"#;
    let text = |sliders: &str| format!("s = {{ ProcessVersion = \"15.4\", {sliders} }}");
    let state = |id: i64| row(json!({"id_local": id, "name": "Step", "dateCreated": id as f64, "text": text("Exposure2012 = 0.5")}));
    let mut master = plain(1, 0, 3);
    master.settings = text("Exposure2012 = 1.25, Clarity2012 = 30, Texture = 20");
    let mut copy = plain(2, 1, 3);
    copy.settings = text("Exposure2012 = -0.5");
    for p in [&mut master, &mut copy] {
        p.xmp = stale.into();
        p.history = vec![state(10)];
        p.snapshots = vec![state(20)];
    }
    let data = catalog_of(vec![master, copy]);
    let (_dir, mut s) = on_disk("left-out-sliders");
    let mut t = twin(&s);
    import(&mut s, &data, false);
    in_one_step(&mut t, &data, false, &mut ImportIndex::default());
    let sliders = |d: &lcc_develop::DevelopSettings| [d.effects.clarity, d.effects.texture, d.effects.dehaze, d.color.vibrance];
    for library in [&s, &t] {
        let photos: Vec<_> = at_path(library, "/lr/0001.jpg").iter().map(|id| library.catalog.photo(*id).unwrap().clone()).collect();
        assert_eq!(photos.len(), 2);
        for p in &photos {
            let own = if p.copy_of.is_some() { [0.0; 4] } else { [30.0, 20.0, 0.0, 0.0] };
            assert_eq!(sliders(&p.develop), own, "{:?}: current", p.copy_name);
            assert_eq!(sliders(&p.history[0].settings), [0.0; 4], "{:?}: step", p.copy_name);
            assert_eq!(sliders(&p.versions[0].settings), [0.0; 4], "{:?}: snapshot", p.copy_name);
        }
    }
}
