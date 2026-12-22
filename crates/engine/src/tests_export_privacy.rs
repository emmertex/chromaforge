//! What an export keeps private: in file names, DNG tags, warnings, and the originals it copies.

use serde_json::json;

use crate::Session;
use crate::export::{ExportFormat, ExportOptions, MetadataFields, MetadataGroup, MetadataPolicy, custom_notes, export_photo, prepare_export};
use crate::rename::{TOKENS, sample_photo};
use crate::tests_xmp::{synthetic_dng_with, temp_dir};

const HOME: (f64, f64) = (48.8566, 2.3522);

fn private_home(s: &mut Session) {
    s.execute("map.saveLocation", &json!({"name": "Home", "lat": HOME.0, "lon": HOME.1, "radius": 2000, "private": true})).unwrap();
}

/// A saved place of the Map module, private or not.
fn save_place(s: &mut Session, name: &str, at: (f64, f64), private: bool) {
    s.execute("map.saveLocation", &json!({"name": name, "lat": at.0, "lon": at.1, "radius": 2000, "private": private})).unwrap();
}

const WORK: (f64, f64) = (51.5074, -0.1278);
const PARK: (f64, f64) = (40.7829, -73.9654);

/// A library whose keyword list keeps `secret` out of exports and knows `Anna` as a person.
fn keyword_library() -> Session {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    s.execute("photo.setMeta", &json!({"ids": [id.0], "keywords": ["harbour", "secret", "Anna"]})).unwrap();
    s.execute("keyword.edit", &json!({"keyword": "secret", "includeOnExport": false})).unwrap();
    s.execute("keyword.edit", &json!({"keyword": "Anna", "person": true})).unwrap();
    s
}

fn tagged_photo() -> lcc_catalog::Photo {
    let mut p = sample_photo();
    p.meta.keywords = vec!["harbour".into(), "secret".into(), "Anna".into()];
    p.meta.gps = Some(HOME);
    p
}

fn name(o: &ExportOptions, s: &Session, p: &lcc_catalog::Photo, template: &str) -> String {
    let o = ExportOptions { naming: format!("x_{template}"), ..o.clone() };
    o.file_name_for(p, &s.catalog, 1).trim_end_matches(".jpg").trim_start_matches("x_").to_string()
}

const PLACES: &str = "{location}+{city}+{state}+{country}";

/// A file name never holds what the export leaves out of the file: keywords not to be exported or of people under
/// Remove Person Info, places under Remove Location or in a private place, and whatever the Metadata choice drops.
#[test]
fn export_file_names_leave_out_what_the_file_leaves_out() {
    let mut s = keyword_library();
    let p = tagged_photo();
    let all = ExportOptions::default();
    let places = "South Pier+Fleetwood+Lancashire+England";
    assert_eq!(name(&all, &s, &p, "{keywords}"), "harbour Anna", "'secret' is not to be exported");
    assert_eq!(name(&all, &s, &p, PLACES), places);
    assert_eq!(name(&all, &s, &p, "{serial}_{job_title}"), "0123456789_Photographer");

    let no_people = ExportOptions { remove_person_info: true, ..all.clone() };
    assert_eq!(name(&no_people, &s, &p, "{keywords}"), "harbour");
    assert_eq!(name(&no_people, &s, &p, PLACES), places);

    let no_location = ExportOptions { remove_location: true, ..all.clone() };
    assert_eq!(name(&no_location, &s, &p, PLACES), "+++");
    assert_eq!(name(&no_location, &s, &p, "{title}"), "Harbour");

    let with = |metadata| ExportOptions { metadata, ..all.clone() };
    let every = "{title}+{keywords}+{city}+{camera}+{serial}+{date}+{rating}+{job_title}+{creator}+{copyright}";
    let by_policy = [
        (MetadataPolicy::None, "+++++++++"),
        (MetadataPolicy::Copyright, "++++++++Ann Lee+© 2026 Ann Lee"),
        (MetadataPolicy::CopyrightContact, "+++++++Photographer+Ann Lee+© 2026 Ann Lee"),
        (MetadataPolicy::AllExceptCamera, "Harbour+harbour Anna+Fleetwood+++20260114+4+Photographer+Ann Lee+© 2026 Ann Lee"),
    ];
    for (policy, want) in by_policy {
        assert_eq!(name(&with(policy), &s, &p, every), want, "{policy:?}");
    }
    let custom = ExportOptions {
        metadata: MetadataPolicy::Custom,
        metadata_fields: MetadataFields::of(&[MetadataGroup::Camera, MetadataGroup::PersonKeywords]),
        ..all.clone()
    };
    assert_eq!(name(&custom, &s, &p, "{camera}+{keywords}+{title}+{city}"), "Canon EOS R5+Anna++");

    // a value the photo merely lacks is no setting's doing: the date falls back to the import time as before
    let mut undated = p.clone();
    undated.captured = None;
    assert_eq!(name(&all, &s, &undated, "{date}"), "20260120");

    private_home(&mut s);
    assert_eq!(name(&all, &s, &p, PLACES), "+++", "inside a private place");
    let mut away = p.clone();
    away.meta.gps = Some((HOME.0 + 1.0, HOME.1));
    assert_eq!(name(&all, &s, &away, PLACES), places);

    // Rename Photos is no export: the values are the photo's own
    assert_eq!(crate::rename::expand("{city}_{keywords}", &p, 1), "Fleetwood_harbour secret Anna.CR3");
}

/// Every token that names a metadata value is covered: with no metadata written, only the tokens that don't come
/// from metadata give anything.
#[test]
fn no_naming_tag_gets_past_metadata_none() {
    let s = Session::with_demo();
    let p = sample_photo();
    let o = ExportOptions { metadata: MetadataPolicy::None, ..Default::default() };
    let not_metadata = ["{name}", "{num}", "{seq}", "{seq:3}", "{folder}", "{ext}"];
    for token in TOKENS.iter().filter(|t| !t.tag.starts_with("{text:")) {
        for tag in std::iter::once(&token.tag).chain(token.aliases) {
            let got = name(&o, &s, &p, tag);
            let kept = not_metadata.contains(&token.tag);
            assert_eq!(!got.is_empty(), kept, "{tag} gave {got:?}");
        }
    }
}

/// A photo whose every value of a naming tag is a word of its own, so that what a name holds is traced to the field it
/// came from (and compared with what the exported record holds there).
fn sentinel_photo() -> lcc_catalog::Photo {
    let mut p = sample_photo();
    let m = &mut p.meta;
    m.title = "Stitle".into();
    m.headline = "Sheadline".into();
    m.caption = "Scaption".into();
    m.description_writer = "Swriter".into();
    m.category = "Scategory".into();
    m.alt_text = "Salttext".into();
    m.extended_description = "Sextended".into();
    m.copyright = "Scopyright".into();
    m.creator = "Screator".into();
    m.contact.job_title = "Sjobtitle".into();
    m.location = "Ssublocation".into();
    m.city = "Scity".into();
    m.state = "Sstate".into();
    m.country = "Scountry".into();
    m.keywords = vec!["Skeyword".into()];
    m.camera = "Scamera".into();
    m.camera_make = "Smake".into();
    m.camera_model = "Smodel".into();
    m.camera_serial = "Sserial".into();
    m.lens = "Slens".into();
    p
}

/// Every metadata choice an export has: the policies, a custom selection of each group alone, of none and of all.
fn every_metadata_choice() -> Vec<(String, ExportOptions)> {
    let with = |metadata| ExportOptions { metadata, ..Default::default() };
    let mut out = vec![("the default".to_string(), ExportOptions::default())];
    for policy in
        [MetadataPolicy::All, MetadataPolicy::AllExceptCamera, MetadataPolicy::Copyright, MetadataPolicy::CopyrightContact, MetadataPolicy::None]
    {
        out.push((format!("{policy:?}"), with(policy)));
    }
    let custom = |groups: &[MetadataGroup]| ExportOptions {
        metadata: MetadataPolicy::Custom,
        metadata_fields: MetadataFields::of(groups),
        ..Default::default()
    };
    out.push(("custom, nothing ticked".into(), custom(&[])));
    out.push(("custom, everything ticked".into(), custom(&MetadataGroup::ALL.map(|(g, _)| g))));
    for (group, key) in MetadataGroup::ALL {
        out.push((format!("custom, only {key}"), custom(&[group])));
    }
    let hidden = ExportOptions { remove_location: true, ..ExportOptions::default() };
    out.push(("the default without location".into(), hidden));
    out
}

/// The file name's value for every naming tag under every metadata choice is what the exported record holds for it:
/// the name has the tag's value exactly when the file does, from the field the tag stands for, and a field the choice
/// leaves out of the file never appears in the name. (The oracle is the record itself, `export_metadata`: a tag mapped
/// to another tag's field, or left out of the table, is found under the choice that tells the two apart.)
#[test]
fn every_naming_tag_has_what_the_exported_record_holds_under_every_metadata_choice() {
    let s = Session::with_demo();
    let p = sentinel_photo();
    // not information a metadata choice leaves out of a file
    let own = ["name", "num", "seq", "folder", "ext"];
    let mut checked = 0;
    let mut non_empty_under_a_restriction = 0;
    for (case, o) in every_metadata_choice() {
        let record = crate::export::export_metadata(&p, &s.catalog, &o).unwrap_or_default();
        let shown = format!("{record:?}");
        for token in TOKENS.iter().filter(|t| !t.tag.starts_with("{text:")) {
            for tag in std::iter::once(&token.tag).chain(token.aliases) {
                let word = tag.trim_start_matches('{').trim_end_matches('}').split(':').next().unwrap_or_default().to_ascii_lowercase();
                let value = crate::rename::expand_tokens(tag, &p, 1, 3);
                let expected = match word.as_str() {
                    w if own.contains(&w) || w == "filename" || w == "n" => value.clone(),
                    // the formatted values: the photo's own, when the record has the field they come from
                    "date" => {
                        if record.capture_time.is_some() {
                            value.clone()
                        } else {
                            String::new()
                        }
                    }
                    "camera" | "serial" => {
                        if record.make.is_some() || record.model.is_some() {
                            value.clone()
                        } else {
                            String::new()
                        }
                    }
                    "lens" => {
                        if record.lens_model.is_some() {
                            value.clone()
                        } else {
                            String::new()
                        }
                    }
                    "iso" => {
                        if record.iso.is_some() {
                            value.clone()
                        } else {
                            String::new()
                        }
                    }
                    "aperture" => {
                        if record.f_number.is_some() {
                            value.clone()
                        } else {
                            String::new()
                        }
                    }
                    "shutter" => {
                        if record.exposure_time.is_some() {
                            value.clone()
                        } else {
                            String::new()
                        }
                    }
                    "focal" => {
                        if record.focal_length.is_some() {
                            value.clone()
                        } else {
                            String::new()
                        }
                    }
                    "rating" => {
                        if record.rating.is_some() {
                            value.clone()
                        } else {
                            String::new()
                        }
                    }
                    // the text values: the sentinel of the tag's own field, when the record holds that very word
                    "title"
                    | "headline"
                    | "caption"
                    | "description_writer"
                    | "category"
                    | "alt_text"
                    | "extended_description"
                    | "copyright"
                    | "creator"
                    | "job_title"
                    | "location"
                    | "city"
                    | "state"
                    | "country"
                    | "keywords" => {
                        assert!(value.starts_with('S'), "{case}: {tag} has no sentinel in the fixture: {value:?}");
                        if shown.contains(&format!("\"{value}\"")) { value.clone() } else { String::new() }
                    }
                    other => panic!("{case}: the naming tag {{{other}}} has no oracle here: say which field of the record it stands for"),
                };
                let got = name(&o, &s, &p, tag);
                assert_eq!(got, crate::export::portable_stem(&expected), "{case}: {tag}");
                checked += 1;
                if !got.is_empty() && !own.contains(&word.as_str()) && case != "the default" && case != "All" {
                    non_empty_under_a_restriction += 1;
                }
            }
        }
    }
    assert!(checked > 600, "every tag, every spelling, every choice: {checked}");
    assert!(non_empty_under_a_restriction > 50, "the walk finds values kept as well as values left out: {non_empty_under_a_restriction}");
}

/// The export says which tags it left empty, and a waiting export takes its name again (FX-243): a place marked
/// private while it waited does not stay in the file name.
#[test]
fn a_waiting_export_is_named_by_the_privacy_choices_it_starts_with() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    s.execute("photo.setMeta", &json!({"ids": [id.0], "gps": [HOME.0, HOME.1], "city": "Paris"})).unwrap();
    let o = ExportOptions { naming: "trip_{city}".into(), ..Default::default() };
    let mut waiting = prepare_export(&mut s, id, &o, 1).unwrap();
    assert_eq!(waiting.file_name, "trip_Paris.jpg");
    private_home(&mut s);
    waiting.refresh_privacy(&s);
    assert_eq!(waiting.file_name, "trip_.jpg");
    let e = waiting.run().unwrap();
    assert_eq!(e.file_name, "trip_.jpg");
    assert!(e.warnings.iter().any(|w| w.contains("{city}") && w.contains("left empty")), "{:?}", e.warnings);
    // nothing withheld, nothing said
    let e = export_photo(&mut s, id, &ExportOptions { naming: "{name}".into(), ..Default::default() }, 1).unwrap();
    assert!(!e.warnings.iter().any(|w| w.contains("left empty")), "{:?}", e.warnings);
}

/// A photo located only by its country code has that removed too, and a custom selection says so.
#[test]
fn a_country_code_alone_is_a_location_the_custom_notes_name() {
    let s = Session::with_demo();
    let mut p = sample_photo();
    for field in [&mut p.meta.location, &mut p.meta.city, &mut p.meta.state, &mut p.meta.country] {
        field.clear();
    }
    let o = ExportOptions {
        metadata: MetadataPolicy::Custom,
        metadata_fields: MetadataFields::of(&[MetadataGroup::PlaceNames]),
        remove_location: true,
        ..Default::default()
    };
    assert!(custom_notes(&p, &s.catalog, &o, "a").is_empty(), "no location, no note");
    p.meta.country_code = "GB".into();
    let notes = custom_notes(&p, &s.catalog, &o, "a");
    assert!(notes.iter().any(|n| n.contains("Remove Location")), "{notes:?}");
}

fn library_of(file: &str, bytes: &[u8], tag: &str) -> (Session, lcc_catalog::PhotoId, lcc_testkit::TempDir) {
    let dir = temp_dir(tag);
    let src = dir.join(file);
    std::fs::write(&src, bytes).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    (s, id, dir)
}

fn original() -> ExportOptions {
    ExportOptions { format: ExportFormat::Original, ..Default::default() }
}

/// Put the library's position for `id` somewhere else, as a user moving it on the map does: the file keeps its own.
fn move_away(s: &mut Session, id: lcc_catalog::PhotoId) {
    s.execute("photo.setMeta", &json!({"ids": [id.0], "gps": [-41.29, 174.78]})).unwrap();
}

/// A clip that could not be probed (no `Photo::video`) is a movie all the same: its original is not copied when it
/// must not carry a location.
#[test]
fn a_clip_that_cannot_be_probed_is_refused_like_any_movie() {
    let (mut s, id, _dir) = library_of("clip.mp4", b"not a movie at all", "privacy-unprobed-video");
    let p = s.catalog.photo(id).unwrap();
    assert!(p.video.is_none() && p.kind == lcc_catalog::MediaKind::Video, "the fixture is a clip with no facts");
    let o = ExportOptions { remove_location: true, ..original() };
    let err = export_photo(&mut s, id, &o, 1).err().expect("refused");
    assert!(err.contains("video clip") && err.contains("can't be decoded"), "{err}");
    assert!(export_photo(&mut s, id, &original(), 1).is_ok(), "nothing to remove: copied");
    private_home(&mut s);
    assert!(export_photo(&mut s, id, &original(), 1).is_err(), "its position can't be checked");
}

/// A clip recorded in a private place keeps that position in its file wherever the library puts it, and no reader
/// here checks a movie in full: with a private place in the library no clip's original is copied.
#[test]
fn a_private_place_stops_a_clips_original_from_being_copied() {
    let dir = temp_dir("privacy-video-private");
    let clip = dir.join("clip.mp4");
    lcc_video::test_util::write_clip(&clip, 64, 48, 10, |_| 120, &[("©xyz", "+48.8566+002.3522/")]);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [clip.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    move_away(&mut s, id);
    assert!(export_photo(&mut s, id, &original(), 1).is_ok(), "no private place: copied");
    let mut waiting = prepare_export(&mut s, id, &original(), 1).unwrap();
    private_home(&mut s);
    let err = export_photo(&mut s, id, &original(), 1).err().expect("refused");
    assert!(err.contains("private places") && err.contains("another format"), "{err}");
    waiting.refresh_privacy(&s);
    assert!(waiting.run().is_err(), "a waiting export too");
}

/// A clip's original is refused when ANY saved place is private, however many places the library holds that are not:
/// the usual library has Home private beside others that are plain names.
#[test]
fn a_private_place_beside_a_plain_one_still_stops_a_clips_original() {
    let (mut s, id, _dir) = library_of("clip.mp4", b"not a movie at all", "privacy-clip-private-and-plain");
    save_place(&mut s, "Park", PARK, false);
    assert!(export_photo(&mut s, id, &original(), 1).is_ok(), "only a plain place: copied");
    private_home(&mut s);
    let err = export_photo(&mut s, id, &original(), 1).err().expect("refused");
    assert!(err.contains("private places"), "{err}");
    // and the other way round: the private place is not the only one, nor the first by name
    let (mut s, id, _dir) = library_of("clip.mp4", b"not a movie at all", "privacy-clip-plain-first");
    save_place(&mut s, "Park", PARK, false);
    save_place(&mut s, "Work", WORK, true);
    save_place(&mut s, "Zoo", (-33.8, 151.2), false);
    assert!(export_photo(&mut s, id, &original(), 1).err().expect("refused").contains("private places"));
}

/// A file positioned in the second of two private places is refused, as one in the first is: the check asks whether
/// the position is inside ANY private place.
#[test]
fn a_position_in_any_of_several_private_places_stops_an_original() {
    let bytes = jpeg_of(Some(gps(WORK.0, WORK.1)), &[]);
    let (mut s, id, _dir) = library_of("a.jpg", &bytes, "privacy-two-places");
    move_away(&mut s, id);
    private_home(&mut s);
    // a plain place beside them changes nothing
    save_place(&mut s, "Park", PARK, false);
    assert!(export_photo(&mut s, id, &original(), 1).is_ok(), "the file is in none of the private places");
    save_place(&mut s, "Work", WORK, true);
    let err = export_photo(&mut s, id, &original(), 1).err().expect("refused: it is in the second private place");
    assert!(err.contains("can't remove the location"), "{err}");
    // the first as well
    let (mut s, id, _dir) = library_of("a.jpg", &jpeg_of(Some(gps(HOME.0, HOME.1)), &[]), "privacy-two-places-first");
    move_away(&mut s, id);
    private_home(&mut s);
    save_place(&mut s, "Work", WORK, true);
    assert!(export_photo(&mut s, id, &original(), 1).is_err());
}

/// Every reason an Original is read for ([`crate::export::LocationReason`]) refuses a file that is too large to be
/// copied unread and holds a location: none can be skipped by the branch that takes the file's bytes.
#[test]
fn every_reason_to_read_a_large_original_refuses_the_location_it_finds() {
    use crate::export::LocationReason;
    for reason in LocationReason::ALL {
        let (mut s, id, dir) = library_of("a.jpg", &jpeg_of(Some(gps(HOME.0, HOME.1)), &[]), "privacy-large-reasons");
        grow_past_copy_size(&dir, "a.jpg");
        let mut o = original();
        move_away(&mut s, id);
        let copied = export_photo(&mut s, id, &o, 1).unwrap();
        assert!(matches!(copied.body, crate::export::ExportedBody::Copy { .. }), "{reason:?}: no reason yet: copied file to file");
        match reason {
            LocationReason::Removed => o.remove_location = true,
            LocationReason::PrivatePlaces => private_home(&mut s),
            LocationReason::Cleared => clear_position(&mut s, id),
        }
        let err = export_photo(&mut s, id, &o, 1).err().unwrap_or_else(|| panic!("{reason:?}: refused"));
        assert!(err.contains("location") || err.contains("GPS position"), "{reason:?}: {err}");
    }
}

/// The reasons are each listed on their own, and none for a file nothing is asked of.
#[test]
fn the_reasons_to_read_an_original_are_listed_one_by_one() {
    use crate::export::{LocationReason, location_reasons};
    let home = lcc_geo::SavedLocation::new("Home", HOME.0, HOME.1, 100.0, true).unwrap();
    assert!(location_reasons(false, false, &[]).is_empty());
    assert_eq!(location_reasons(true, false, &[]), [LocationReason::Removed]);
    assert_eq!(location_reasons(false, true, &[]), [LocationReason::Cleared]);
    assert_eq!(location_reasons(false, false, std::slice::from_ref(&home)), [LocationReason::PrivatePlaces]);
    assert_eq!(location_reasons(true, true, &[home]), [LocationReason::Removed, LocationReason::PrivatePlaces, LocationReason::Cleared]);
}

/// A clip that couldn't be probed is a clip for every decision of an export: it is refused as an Original that must not
/// carry a location, and a rendered export (or its preview) of it is refused too, rather than written as a picture of
/// a placeholder.
#[test]
fn a_clip_that_cannot_be_probed_is_a_clip_for_every_export_decision() {
    let (mut s, id, _dir) = library_of("clip.mp4", b"not a movie at all", "privacy-unprobed-agree");
    assert!(crate::export::is_video_clip(s.catalog.photo(id).unwrap()), "decided by its kind, probed or not");
    let rendered = ExportOptions::default();
    for (what, err) in [
        ("export", export_photo(&mut s, id, &rendered, 1).err()),
        ("prepare", prepare_export(&mut s, id, &rendered, 1).err()),
        ("preview", crate::export::prepare_preview(&mut s, id, &rendered).err()),
    ] {
        let err = err.unwrap_or_else(|| panic!("{what}: refused"));
        assert!(err.contains("clip.mp4") && err.contains("video clip") && err.contains("can't be decoded"), "{what}: {err}");
    }
    // a photo is no clip
    let (mut s, id, _dir) = library_of("a.jpg", &jpeg_of(None, &[]), "privacy-photo-is-no-clip");
    assert!(!crate::export::is_video_clip(s.catalog.photo(id).unwrap()));
    assert!(export_photo(&mut s, id, &rendered, 1).is_ok());
}

/// A waiting video clip takes its privacy choices again as a photo does: its file name and what is said of the movie
/// (which names the file, and lists the metadata the movie went without) follow the place marked private meanwhile, so
/// no warning keeps the old name with the place in it.
#[test]
fn a_waiting_movies_notes_are_made_again_with_its_name() {
    let dir = temp_dir("privacy-waiting-movie");
    let clip = dir.join("clip.mp4");
    lcc_video::test_util::write_clip(&clip, 64, 48, 10, |_| 120, &[]);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [clip.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    assert!(s.catalog.photo(id).unwrap().video.is_some(), "the fixture is a probed clip");
    s.execute("photo.setMeta", &json!({"ids": [id.0], "gps": [HOME.0, HOME.1], "city": "Paris", "caption": "Pont"})).unwrap();
    let o = ExportOptions { naming: "trip_{city}".into(), ..Default::default() };
    let mut waiting = prepare_export(&mut s, id, &o, 1).unwrap();
    let (name, notes) = waiting.name_and_notes();
    assert_eq!(name, "trip_Paris.mp4");
    assert!(
        notes
            .iter()
            .any(|n| n.starts_with("trip_Paris.mp4: movies are written without photo metadata") && n.contains("location") && n.contains("caption")),
        "{notes:?}"
    );
    private_home(&mut s);
    waiting.refresh_privacy(&s);
    let (name, notes) = waiting.name_and_notes();
    assert_eq!(name, "trip_.mp4", "the place is out of the name");
    assert!(notes.iter().all(|n| !n.contains("Paris")), "no note keeps the old name: {notes:?}");
    assert!(
        notes.iter().any(|n| n.starts_with("trip_.mp4: movies are written without photo metadata")),
        "the notes name the file as it is: {notes:?}"
    );
    // what the movie was written without no longer lists the position that is private now
    assert!(notes.iter().any(|n| n.contains("caption") && !n.contains("location")), "{notes:?}");
    let said = |notes: &[String]| notes.iter().find(|n| n.contains("movies are written without photo metadata")).cloned().unwrap_or_default();
    let before = prepare_export(&mut s, id, &o, 1).unwrap().name_and_notes().1;
    assert_eq!(said(&before), said(&notes), "a fresh preparation says the same as a refreshed one");
}

fn jpeg_of(exif: Option<lcc_meta::Gps>, packets: &[String]) -> Vec<u8> {
    let pixels = [96u8; 12];
    let image = lcc_codecs::EncodeImage::new(2, 2, 3, lcc_codecs::Samples::U8(&pixels));
    let exif = exif.map(|g| lcc_meta::write_exif(&lcc_meta::Metadata { gps: Some(g), ..Default::default() }).unwrap());
    let meta = lcc_codecs::EncodeMeta { exif: exif.as_deref(), ..Default::default() };
    let jpeg = lcc_codecs::encode_jpeg(&image, 90, lcc_codecs::ChromaSubsampling::S444, &meta).unwrap();
    let mut out = jpeg[..2].to_vec();
    for packet in packets {
        let mut payload = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
        payload.extend(packet.as_bytes());
        out.extend([0xff, 0xe1]);
        out.extend(((payload.len() + 2) as u16).to_be_bytes());
        out.extend(payload);
    }
    out.extend(&jpeg[2..]);
    out
}

fn gps(latitude: f64, longitude: f64) -> lcc_meta::Gps {
    lcc_meta::Gps { latitude, longitude, altitude: None }
}

fn packet_at(latitude: f64, longitude: f64) -> String {
    lcc_meta::write_xmp(&lcc_meta::Metadata { gps: Some(gps(latitude, longitude)), ..Default::default() }, None)
}

fn shown_at(latitude: &str, longitude: &str) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:Iptc4xmpExt="http://iptc.org/std/Iptc4xmpExt/2008-02-29/" xmlns:exif="http://ns.adobe.com/exif/1.0/"><Iptc4xmpExt:LocationCreated><rdf:Bag><rdf:li rdf:parseType="Resource"><exif:GPSLatitude>{latitude}</exif:GPSLatitude><exif:GPSLongitude>{longitude}</exif:GPSLongitude></rdf:li></rdf:Bag></Iptc4xmpExt:LocationCreated></rdf:Description></rdf:RDF></x:xmpmeta>"#
    )
}

/// The private-place check of an Original reads every position the file states, not the one `extract` projects: a
/// later XMP packet, the Exif position behind an XMP one, an IPTC Extension location; a position it can't read
/// refuses too. A file whose positions are all elsewhere is copied.
#[test]
fn an_original_is_checked_against_private_places_in_every_packet() {
    let away = packet_at(-41.29, 174.78);
    let home = packet_at(HOME.0, HOME.1);
    let city = lcc_meta::write_xmp(&lcc_meta::Metadata { city: Some("Wellington".into()), ..Default::default() }, None);
    let refused: [(&str, Vec<u8>); 5] = [
        ("second packet", jpeg_of(None, &[away.clone(), home.clone()])),
        ("Exif behind XMP", jpeg_of(Some(gps(HOME.0, HOME.1)), std::slice::from_ref(&away))),
        ("location structure", jpeg_of(None, &[away.clone(), shown_at("48,51.396N", "2,21.132E")])),
        ("unreadable coordinates", jpeg_of(None, &[away.clone(), shown_at("48.8566", "2.3522")])),
        ("unreadable packet", jpeg_of(None, &[away.clone(), "<x:xmpmeta".into()])),
    ];
    for (case, bytes) in refused {
        let (mut s, id, _dir) = library_of("a.jpg", &bytes, "privacy-packets");
        move_away(&mut s, id);
        assert!(export_photo(&mut s, id, &original(), 1).is_ok(), "{case}: no private place, copied");
        private_home(&mut s);
        let err = export_photo(&mut s, id, &original(), 1).err().unwrap_or_else(|| panic!("{case}: refused"));
        assert!(err.contains("export as JPEG or TIFF"), "{case}: {err}");
    }
    for (case, bytes) in [
        ("positions elsewhere", jpeg_of(Some(gps(-41.29, 174.78)), &[away.clone(), shown_at("41,17.4S", "174,46.8E")])),
        ("no position", jpeg_of(None, &[city])),
    ] {
        let (mut s, id, _dir) = library_of("a.jpg", &bytes, "privacy-elsewhere");
        private_home(&mut s);
        let e = export_photo(&mut s, id, &original(), 1).unwrap_or_else(|e| panic!("{case}: {e}"));
        assert_eq!(e.contents().unwrap(), bytes, "{case}: copied byte for byte");
    }
}

/// A raw DNG export under a choice without the camera writes no Make or Model (the `UniqueCameraModel` stays).
#[test]
fn a_dng_export_without_the_camera_writes_no_make_or_model() {
    let meta = lcc_meta::Metadata { make: Some("Acme".into()), model: Some("Shooter 1".into()), ..Default::default() };
    let (mut s, id, _dir) = library_of("a.dng", &synthetic_dng_with(None, meta), "privacy-dng-camera");
    for (metadata, camera) in [
        (MetadataPolicy::All, true),
        (MetadataPolicy::AllExceptCamera, false),
        (MetadataPolicy::CopyrightContact, false),
        (MetadataPolicy::Copyright, false),
        (MetadataPolicy::None, false),
    ] {
        let o = ExportOptions { format: ExportFormat::Dng, metadata, ..Default::default() };
        let bytes = export_photo(&mut s, id, &o, 1).unwrap().into_contents().unwrap();
        let tiff = lcc_tiff::Tiff::parse(&bytes).unwrap();
        let ifd = &tiff.ifds[0];
        assert_eq!(ifd.string(lcc_tiff::tags::MAKE).is_some(), camera, "{metadata:?}: Make");
        assert_eq!(ifd.string(lcc_tiff::tags::MODEL).is_some(), camera, "{metadata:?}: Model");
        assert_eq!(ifd.string(lcc_tiff::tags::UNIQUE_CAMERA_MODEL).as_deref().map(str::trim), Some("Acme Shooter 1"), "{metadata:?}");
    }
}

/// An Original is the file itself: under Remove Person Info the export says its embedded names went out with it.
#[test]
fn an_original_under_remove_person_info_says_the_file_is_unchanged() {
    let meta = lcc_meta::Metadata { keywords: vec!["Anna".into()], ..Default::default() };
    let (mut s, id, _dir) = library_of("a.jpg", &jpeg_of(None, &[lcc_meta::write_xmp(&meta, None)]), "privacy-people");
    let warned = |s: &mut Session, o: &ExportOptions| {
        let e = export_photo(s, id, o, 1).unwrap();
        e.warnings.iter().any(|w| w.contains("Remove Person Info does not change an original file"))
    };
    assert!(warned(&mut s, &ExportOptions { remove_person_info: true, ..original() }));
    assert!(!warned(&mut s, &original()));
    assert!(!warned(&mut s, &ExportOptions { remove_person_info: true, ..Default::default() }), "a rendered file leaves them out");
}

/// A tag left empty at the front of a name takes its separator with it; a separator the template itself starts with
/// stays, as does one in front of a value the photo merely lacks.
#[test]
fn a_withheld_leading_tag_leaves_no_separator_in_front() {
    let s = Session::with_demo();
    let mut p = sample_photo();
    let named = |p: &lcc_catalog::Photo, metadata, naming: &str| {
        ExportOptions { metadata, naming: naming.into(), ..Default::default() }.file_name_for(p, &s.catalog, 1)
    };
    let stem = p.file_name.rsplit_once('.').map_or(p.file_name.clone(), |(stem, _)| stem.to_string());
    let none = MetadataPolicy::None;
    assert_eq!(named(&p, none, "{date}-{seq}"), "001.jpg");
    assert_eq!(named(&p, none, "{date}_{title} {seq}"), "001.jpg");
    assert_eq!(named(&p, none, "-{date}-{seq}"), "--001.jpg");
    assert_eq!(named(&p, none, "_{title}"), "_.jpg");
    assert_eq!(named(&p, none, "{date}-{title}"), format!("{stem}.jpg"), "nothing left: the original name");
    assert_eq!(named(&p, none, "{date}-CON"), "CON_.jpg", "what the trim uncovers is still made portable");
    p.meta.title.clear();
    assert_eq!(named(&p, MetadataPolicy::All, "{title}-{seq}"), "-001.jpg");
}

/// What a withheld tag leaves in front is decided by the template, not by the expanded text: a photo whose own name starts
/// with `_` or `-` keeps it. Before, the whole expansion had its leading `-`, `_` and spaces trimmed, so a camera's
/// `_DSC0001.NEF` came out as `DSC0001` and collided with the camera's `DSC0001`.
#[test]
fn a_withheld_tag_never_trims_the_photos_own_leading_separator() {
    let s = Session::with_demo();
    let mut p = sample_photo();
    let copyright = MetadataPolicy::Copyright;
    let named = |p: &lcc_catalog::Photo, metadata, naming: &str| {
        ExportOptions { metadata, naming: naming.into(), ..Default::default() }.file_name_for(p, &s.catalog, 1)
    };
    assert!(p.meta.title.len() > 1 && p.meta.city.len() > 1, "the sample photo has values for the tags withheld below");
    for (file, stem) in [("_DSC0001.NEF", "_DSC0001"), ("-1.NEF", "-1"), ("__a_b.NEF", "__a_b")] {
        p.file_name = file.into();
        // the title is withheld at the front, with the separator after it: the name's own start is kept
        assert_eq!(named(&p, copyright, "{title}-{name}"), format!("{stem}.jpg"), "{file}");
        assert_eq!(named(&p, copyright, "{title}_{city} {name}"), format!("{stem}.jpg"), "{file}: two withheld tags, separators between and after");
        assert_eq!(named(&p, copyright, "{title}{name}"), format!("{stem}.jpg"), "{file}: no separator between");
        // nothing withheld: the name as it always was
        assert_eq!(named(&p, MetadataPolicy::All, "{name}"), format!("{stem}.jpg"), "{file}");
        // every tag withheld: the original name, whatever it starts with
        assert_eq!(named(&p, copyright, "{title}-{city}"), format!("{stem}.jpg"), "{file}: all empty");
        // a withheld tag after the name leaves its separator behind (as `trip_{city}` does): the front is untouched
        assert_eq!(named(&p, copyright, "{name}-{title}"), format!("{stem}-.jpg"), "{file}");
        // only the separators after the withheld tag go; the template's own text after them stays
        assert_eq!(named(&p, copyright, "{title}-v2-{name}"), format!("v2-{stem}.jpg"), "{file}");
        // a separator the template starts with, or one before a withheld tag, is the template's
        assert_eq!(named(&p, copyright, "_{title}{name}"), format!("_{stem}.jpg"), "{file}");
        assert_eq!(named(&p, copyright, "x-{title}-{name}"), format!("x--{stem}.jpg"), "{file}");
    }
}

/// Set or clear the library's position for `id`, as the map does (clearing one marks it removed).
fn set_position(s: &mut Session, id: lcc_catalog::PhotoId, position: Option<(f64, f64)>) {
    let mut meta = s.catalog.photo(id).unwrap().meta.clone();
    meta.gps = position;
    s.catalog.apply(lcc_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
}

/// The library held a position for `id` and then cleared it.
fn clear_position(s: &mut Session, id: lcc_catalog::PhotoId) {
    set_position(s, id, Some(HOME));
    set_position(s, id, None);
    assert!(s.catalog.photo(id).unwrap().meta.gps_removed.is_some(), "the position counts as removed");
}

/// Grow the imported original past the size an Original is copied file to file from, keeping what it holds.
fn grow_past_copy_size(dir: &std::path::Path, file: &str) {
    std::fs::OpenOptions::new().write(true).open(dir.join(file)).unwrap().set_len(40 << 20).unwrap();
}

/// A position cleared in the library stops a clip's original too, also for an export that was waiting when it was
/// cleared: the movie still holds it, and no later check reads a movie's location.
#[test]
fn a_cleared_position_stops_a_clips_original_from_being_copied() {
    let dir = temp_dir("privacy-video-cleared");
    let clip = dir.join("clip.mp4");
    lcc_video::test_util::write_clip(&clip, 64, 48, 10, |_| 120, &[("©xyz", "+48.8584+002.2945/")]);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [clip.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    set_position(&mut s, id, Some(HOME));
    let e = export_photo(&mut s, id, &original(), 1).unwrap();
    assert!(e.contents().unwrap().windows(9).any(|w| w == b"+48.8584+"), "with its position it is copied");
    let mut waiting = prepare_export(&mut s, id, &original(), 1).unwrap();
    set_position(&mut s, id, None);
    let err = export_photo(&mut s, id, &original(), 1).err().expect("refused");
    assert!(err.contains("video clip") && err.contains("can't remove the location"), "{err}");
    waiting.refresh_privacy(&s);
    let err = waiting.run().err().expect("a waiting export too");
    assert!(err.contains("video clip"), "{err}");
}

/// FX-243: a position cleared while an Original waited its turn is not copied with it.
#[test]
fn a_waiting_original_takes_a_position_cleared_while_it_waited() {
    let (mut s, id, _dir) = library_of("a.jpg", &jpeg_of(Some(gps(HOME.0, HOME.1)), &[]), "privacy-waiting-cleared");
    assert!(s.catalog.photo(id).unwrap().meta.gps.is_some(), "the position was imported");
    let mut waiting = prepare_export(&mut s, id, &original(), 1).unwrap();
    set_position(&mut s, id, None);
    waiting.refresh_privacy(&s);
    let err = waiting.run().err().expect("refused");
    assert!(err.contains("cleared in the library"), "{err}");
}

/// FX-243: the sidecar of a waiting Original leaves out a keyword set not to export while it waited.
#[test]
fn a_waiting_originals_sidecar_leaves_out_a_keyword_withheld_while_it_waited() {
    let meta = lcc_meta::Metadata { keywords: vec!["harbour".into(), "secret".into()], ..Default::default() };
    let (mut s, id, _dir) = library_of("a.jpg", &jpeg_of(None, &[lcc_meta::write_xmp(&meta, None)]), "privacy-waiting-sidecar");
    let keywords = |e: crate::export::Exported| {
        assert_eq!(e.sidecars.len(), 1);
        lcc_meta::parse_xmp(std::str::from_utf8(&e.sidecars[0].1).unwrap()).unwrap().metadata.keywords
    };
    let mut waiting = prepare_export(&mut s, id, &original(), 1).unwrap();
    let as_queued = prepare_export(&mut s, id, &original(), 1).unwrap();
    s.execute("keyword.edit", &json!({"keyword": "secret", "includeOnExport": false})).unwrap();
    waiting.refresh_privacy(&s);
    assert_eq!(keywords(waiting.run().unwrap()), ["harbour"]);
    assert!(keywords(as_queued.run().unwrap()).iter().any(|k| k == "secret"), "the fixture's sidecar holds it without the refresh");
}

/// A large Original is copied file to file only when nothing in it has to be checked: with a position cleared in the
/// library it is read, and the position it still holds refuses it (#1662).
#[test]
fn a_large_original_with_a_cleared_position_is_still_checked() {
    let (mut s, id, dir) = library_of("a.jpg", &jpeg_of(Some(gps(HOME.0, HOME.1)), &[]), "privacy-large-cleared");
    grow_past_copy_size(&dir, "a.jpg");
    let e = export_photo(&mut s, id, &original(), 1).unwrap();
    assert!(matches!(e.body, crate::export::ExportedBody::Copy { .. }), "nothing to check: copied file to file");
    set_position(&mut s, id, None);
    let err = export_photo(&mut s, id, &original(), 1).err().expect("refused");
    assert!(err.contains("cleared in the library"), "{err}");
}

/// The same with a private place in the library: a large Original taken inside it, moved elsewhere in the library, is
/// read and refused.
#[test]
fn a_large_original_taken_in_a_private_place_is_still_checked() {
    let (mut s, id, dir) = library_of("a.jpg", &jpeg_of(Some(gps(HOME.0, HOME.1)), &[]), "privacy-large-private");
    grow_past_copy_size(&dir, "a.jpg");
    move_away(&mut s, id);
    let e = export_photo(&mut s, id, &original(), 1).unwrap();
    assert!(matches!(e.body, crate::export::ExportedBody::Copy { .. }), "no private place: copied file to file");
    private_home(&mut s);
    let err = export_photo(&mut s, id, &original(), 1).err().expect("refused");
    assert!(err.contains("can't remove the location"), "{err}");
}

/// A position that only the walk over the file's raw XMP finds, so that no metadata reader reports one, still refuses
/// the copy after the library's position was cleared: one in a second packet, and one whose value doesn't parse.
#[test]
fn a_cleared_position_is_looked_for_in_every_xmp_packet() {
    let city = lcc_meta::write_xmp(&lcc_meta::Metadata { city: Some("Wellington".into()), ..Default::default() }, None);
    let unreadable = r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:exif="http://ns.adobe.com/exif/1.0/" exif:GPSLatitude="45,60N" exif:GPSLongitude="7,0E"/></rdf:RDF>"#;
    for (case, bytes) in
        [("second packet", jpeg_of(None, &[city.clone(), packet_at(HOME.0, HOME.1)])), ("unreadable value", jpeg_of(None, &[unreadable.into()]))]
    {
        assert!(lcc_meta::try_extract(&bytes).unwrap().gps.is_none(), "{case}: no metadata reader reports a position");
        let (mut s, id, _dir) = library_of("a.jpg", &bytes, "privacy-cleared-packets");
        assert!(export_photo(&mut s, id, &original(), 1).is_ok(), "{case}: nothing cleared: copied");
        clear_position(&mut s, id);
        let err = export_photo(&mut s, id, &original(), 1).err().unwrap_or_else(|| panic!("{case}: refused"));
        assert!(err.contains("cleared in the library"), "{case}: {err}");
    }
}

/// A PNG with an XMP chunk holding `packet` after its end chunk, where the chunk walk doesn't go.
fn png_with_xmp_after_its_end(packet: &str) -> Vec<u8> {
    let img = lcc_raster::Rgba8::from_fn(16, 12, |x, y| [(x * 9) as u8, (y * 11) as u8, 90, 255]);
    let mut png = crate::export::encode_image(&img, &ExportOptions { format: ExportFormat::Png, ..Default::default() }).unwrap();
    // keyword, compression flag and method, language, translated keyword, then the text
    let mut data = b"XML:com.adobe.xmp\0\0\0\0\0".to_vec();
    data.extend(packet.as_bytes());
    png.extend((data.len() as u32).to_be_bytes());
    png.extend(b"iTXt");
    png.extend(data);
    png.extend([0u8; 4]);
    png
}

/// A file whose chunks can't all be walked may hold a location where the walk doesn't go: its copy is refused, both
/// under Remove Location and after the position was cleared.
#[test]
fn an_original_whose_chunks_cannot_all_be_walked_is_refused() {
    let bytes = png_with_xmp_after_its_end(&packet_at(HOME.0, HOME.1));
    assert!(lcc_meta::embedded(&bytes).chunk_walk_incomplete && !lcc_meta::extract(&bytes).has_location(), "the walk misses it");
    let (mut s, id, _dir) = library_of("a.png", &bytes, "privacy-chunks");
    assert!(export_photo(&mut s, id, &original(), 1).is_ok(), "nothing to remove: copied");
    let remove = export_photo(&mut s, id, &ExportOptions { remove_location: true, ..original() }, 1).err().expect("refused");
    assert!(remove.contains("chunk stream is incomplete"), "{remove}");
    clear_position(&mut s, id);
    let cleared = export_photo(&mut s, id, &original(), 1).err().expect("refused");
    assert!(cleared.contains("chunk stream is incomplete"), "{cleared}");
}

/// A JPEG whose XMP packet holds `fields` fields under one long-named property: their flattened keys repeat that name.
fn jpeg_with_long_property_paths(fields: usize) -> Vec<u8> {
    let parent = format!("x:{}", "p".repeat(20_000));
    let children: String = (0..fields).map(|i| format!("<x:f{i}>v</x:f{i}>")).collect();
    let packet = format!(
        r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:x="urn:example"><rdf:Description><{parent} rdf:parseType="Resource">{children}</{parent}></rdf:Description></rdf:RDF>"#
    );
    jpeg_of(None, &[packet])
}

/// An XMP packet with more properties than are read can't be shown to hold no location: the copy is refused.
#[test]
fn an_original_whose_xmp_properties_were_not_all_read_is_refused() {
    let truncated = |bytes: &[u8]| lcc_meta::parse_xmp(lcc_meta::embedded(bytes).xmp.as_deref().unwrap()).unwrap().properties_truncated;
    let (few, many) = (jpeg_with_long_property_paths(2), jpeg_with_long_property_paths(100));
    assert!(!truncated(&few) && truncated(&many), "the fixtures are on either side of the limit");
    for (bytes, refused) in [(few, false), (many, true)] {
        let (mut s, id, _dir) = library_of("a.jpg", &bytes, "privacy-truncated");
        let check = |r: Result<crate::export::Exported, String>| match r {
            Ok(e) => assert!(!refused && e.contents().unwrap() == bytes, "copied"),
            Err(err) => assert!(refused && err.contains("property limit was exceeded"), "{err}"),
        };
        check(export_photo(&mut s, id, &ExportOptions { remove_location: true, ..original() }, 1));
        clear_position(&mut s, id);
        check(export_photo(&mut s, id, &original(), 1));
    }
}

/// A packet whose IPTC Extension location structure `property` holds `fields`.
fn location_structure(property: &str, fields: &str) -> String {
    format!(
        r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:Iptc4xmpExt="http://iptc.org/std/Iptc4xmpExt/2008-02-29/" xmlns:exif="http://ns.adobe.com/exif/1.0/"><Iptc4xmpExt:{property}><rdf:Bag><rdf:li rdf:parseType="Resource">{fields}</rdf:li></rdf:Bag></Iptc4xmpExt:{property}></rdf:Description></rdf:RDF>"#
    )
}

/// A position stated only inside an IPTC Extension location structure is still a position the original holds: after
/// the library's was cleared, the copy is refused. A structure that names a place without one doesn't stop it.
#[test]
fn a_cleared_position_is_looked_for_in_location_structures() {
    let position = "<exif:GPSLatitude>48,51.5040N</exif:GPSLatitude><exif:GPSLongitude>2,17.6700E</exif:GPSLongitude>";
    let name_only = "<Iptc4xmpExt:City>Paris</Iptc4xmpExt:City>";
    for (property, fields, refused) in [("LocationCreated", position, true), ("LocationShown", position, true), ("LocationCreated", name_only, false)]
    {
        let bytes = jpeg_of(None, &[location_structure(property, fields)]);
        let (mut s, id, _dir) = library_of("a.jpg", &bytes, "privacy-cleared-structures");
        assert!(export_photo(&mut s, id, &original(), 1).is_ok(), "{property}: nothing cleared: copied");
        clear_position(&mut s, id);
        match export_photo(&mut s, id, &original(), 1) {
            Ok(e) => assert!(!refused && e.contents().unwrap() == bytes, "{property} {fields}: copied"),
            Err(err) => assert!(refused && err.contains("cleared in the library"), "{property} {fields}: {err}"),
        }
    }
}
