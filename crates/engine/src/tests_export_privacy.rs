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
