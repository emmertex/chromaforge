//! The commands through [`Session::execute`], on real (synthetic) catalogs and libraries in folders.

mod label_review;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize};

use lcc_catalog::fault::{self, Action};
use lcc_catalog::imports::{FailKind, ImportId};
use lcc_catalog::{Op, PhotoId, Source};
use serde_json::{Value, json};

use super::test_support::leave_unfinished;
use super::{job, *};
use crate::EngineError;
use crate::import_question::{ImportQuestion, Question, StoppedHow, UnfinishedState};
use crate::lightroom_fixture::{Field, Table, catalog, catalog_with, label_photos, text};

struct Lib {
    root: lcc_testkit::TempDir,
    s: Session,
}

fn session() -> Session {
    Session::new().with_fs()
}

fn open(root: &Path) -> Session {
    let mut s = session();
    s.open_library(root.join("lib"), false).unwrap();
    s
}

fn lib(tag: &str) -> Lib {
    let root = lcc_testkit::TempDir::new(&format!("lcc-lrimport-{tag}"));
    let s = open(&root);
    Lib { root, s }
}

/// The same catalog, looking different: a value in its header that nothing reads.
fn touch(path: &Path) {
    let mut bytes = std::fs::read(path).unwrap();
    bytes[60] ^= 1;
    std::fs::write(path, bytes).unwrap();
}

fn with(path: &Path, more: Value) -> Value {
    let mut p = json!({"path": path.to_string_lossy()});
    p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    p
}

fn import(s: &mut Session, path: &Path, more: Value) -> Result<Value> {
    s.execute(IMPORT, &with(path, more))
}

#[track_caller]
fn question(r: Result<Value>) -> ImportQuestion {
    match r {
        Err(EngineError::NeedsConfirmation { question: Question::Import(q), .. }) => *q,
        r => panic!("no question: {r:?}"),
    }
}

#[track_caller]
fn stopped(r: Result<Value>) -> (StoppedHow, Value, String) {
    match r {
        Err(EngineError::ImportStopped { how, report, msg }) => (how, *report, msg),
        r => panic!("not stopped: {r:?}"),
    }
}

fn id_of(report: &Value) -> ImportId {
    serde_json::from_value(report["import"].clone()).unwrap()
}

fn name(p: &lcc_catalog::Photo) -> String {
    match &p.source {
        Source::File { path } => path.rsplit(['/', '\\']).next().unwrap().to_string(),
        _ => String::new(),
    }
}

/// The catalogs' photos that are in the library, by file name.
fn paths(s: &Session) -> Vec<String> {
    let mut all: Vec<String> = s.catalog.photos().filter(|p| !p.deleted).map(|p| name(p)).filter(|n| n.ends_with(".ARW")).collect();
    all.sort();
    all
}

fn journal(s: &Session) -> usize {
    s.catalog.imports().len()
}

// ---- what a call may say

#[test]
fn a_call_is_read_strictly() {
    let ok = Request::parse(&json!({"path": "a", "updateExisting": null, "skipRecord": {"phase": "copies", "sourceId": -4}})).unwrap();
    assert_eq!((ok.update_existing, ok.skip_record, ok.on_interrupted), (None, Some((Phase::Copies, -4)), OnInterrupted::Ask));
    let all = json!({"path": "a", "updateExisting": false, "onInterrupted": "startOver", "onRejected": "skip", "confirmImport": true});
    let all = Request::parse(&all).unwrap();
    assert_eq!((all.update_existing, all.skip_rejected, all.confirm_import, all.confirm_discard), (Some(false), true, true, false));
    for (bad, names) in [
        (json!({}), "path"),
        (json!({"path": ""}), "path"),
        (json!({"path": 3}), "path"),
        (json!({"path": "a", "updateExisting": "yes"}), "updateExisting"),
        (json!({"path": "a", "onInterrupted": "Continue"}), "onInterrupted"),
        (json!({"path": "a", "onInterrupted": true}), "onInterrupted"),
        (json!({"path": "a", "onRejected": "ask"}), "onRejected"),
        (json!({"path": "a", "confirmImport": 1}), "confirmImport"),
        (json!({"path": "a", "confirmDiscard": "true"}), "confirmDiscard"),
        (json!({"path": "a", "skipRecord": 3}), "skipRecord"),
        (json!({"path": "a", "skipRecord": {"phase": "masters"}}), "skipRecord"),
        (json!({"path": "a", "skipRecord": {"phase": "masters", "sourceId": 1.5}}), "skipRecord"),
        (json!({"path": "a", "skipRecord": {"phase": "removePhotos", "sourceId": 1}}), "skipRecord"),
        (json!({"path": "a", "skipRecord": {"phase": "photos", "sourceId": 1}}), "skipRecord"),
    ] {
        match Request::parse(&bad) {
            Err(EngineError::BadParams { cmd, msg }) => assert!(cmd == IMPORT && msg.contains(names), "{bad}: {msg}"),
            r => panic!("{bad}: {r:?}"),
        }
    }
    let mut l = lib("ids");
    for cmd in [START_OVER, FORGET] {
        for bad in [json!({}), json!({"import": 5}), json!({"import": "ab"}), json!({"import": "z".repeat(32)}), json!({"import": "0".repeat(32)})] {
            assert!(matches!(l.s.execute(cmd, &bad), Err(EngineError::BadParams { .. })), "{cmd} {bad}");
        }
    }
    let bad = json!({"import": "0".repeat(32), "confirmDiscard": 1});
    assert!(l.s.execute(START_OVER, &bad).unwrap_err().to_string().contains("confirmDiscard"));
}

// ---- an import

/// A photo from a catalog has no serial number, and its original isn't asked for one unless a body of its camera has a
/// default profile. Both importers: into a library in a folder, and into one without.
#[test]
fn an_import_has_no_original_read_for_its_serial_number() {
    for folder in [true, false] {
        let mut l = lib("serials");
        if !folder {
            l.s = session();
        }
        let lr = catalog(&l.root, "a", 3);
        import(&mut l.s, &lr, json!({})).unwrap();
        assert_eq!(paths(&l.s).len(), 3);
        assert_eq!(l.s.file_serials.asked(), 0, "in a folder: {folder}");
    }
}

/// Give the catalog's images the serial numbers `serials` (image, then the value as the catalog has it; `None`: a reference
/// to no row), and a virtual copy of image 1.
fn with_serials(tables: &mut Vec<Table>, serials: &[(i64, Option<Field>)]) {
    let named = |i: i64| (i + 100, i);
    tables.push(Table {
        name: "AgHarvestedExifMetadata",
        columns: "id_local INTEGER PRIMARY KEY, image INTEGER, cameraModelRef INTEGER, cameraSNRef INTEGER",
        rows: serials.iter().map(|(i, _)| vec![Field::Integer(*i), Field::Integer(*i), Field::Null, Field::Integer(named(*i).0)]).collect(),
    });
    tables.push(Table {
        name: "AgInternedExifCameraSN",
        columns: "id_local INTEGER PRIMARY KEY, searchIndex, value",
        rows: serials.iter().filter_map(|(i, v)| Some(vec![Field::Integer(named(*i).0), Field::Null, v.clone()?])).collect(),
    });
    let mut copy = tables[3].rows[0].clone();
    (copy[0], copy[1], copy[5]) = (Field::Integer(500), text("copy-of-1"), Field::Integer(1));
    tables[3].rows.push(copy);
}

/// The photos' serial numbers, Exif's and the other, by file name; a virtual copy's under `copy`.
fn serials(s: &Session) -> std::collections::BTreeMap<String, (String, String)> {
    let own = |p: &lcc_catalog::Photo| if p.copy_of.is_some() { "copy".into() } else { name(p) };
    s.catalog.photos().map(|p| (own(p), (p.meta.camera_serial.clone(), p.meta.maker_serial.clone()))).collect()
}

/// The serial number a catalog gives is on the photo at once, as the one that is searched but tells no bodies apart, in
/// both importers; a smart collection that asks for it has its photos before any original is read.
#[test]
fn a_photo_has_the_serial_number_its_catalog_gives() {
    let long = "9".repeat(lcc_meta::MAX_SERIAL);
    let given = [
        (1, Some(text("  2000123 ")), "2000123"),
        (2, Some(text(&format!("{long}9"))), long.as_str()),
        (3, Some(text(&long)), long.as_str()),
        (4, Some(text("000A")), "000A"),
        (5, Some(text("0000000")), ""),
        (6, Some(text("0")), ""),
        (7, Some(text("  ")), ""),
        (8, Some(Field::Null), ""),
        // (Lightroom writes text; a number is not guessed at)
        (9, Some(Field::Integer(2_000_123)), ""),
        // no such row
        (10, None, ""),
    ];
    for folder in [true, false] {
        let mut l = lib("serials-given");
        if !folder {
            l.s = session();
        }
        let lr = catalog_with(&l.root, "a", 11, |tables| {
            with_serials(tables, &given.clone().map(|(i, v, _)| (i, v)));
            // a rendered file has one as well
            tables[3].rows[3][2] = text("JPG");
            tables[4].rows.clear();
            let albums = tables.iter_mut().find(|t| t.name == "AgLibraryCollection").unwrap();
            albums.rows.push(vec![Field::Integer(3), text("com.adobe.ag.library.smart_collection"), text("My D500"), Field::Null]);
            tables.push(Table {
                name: "AgLibraryCollectionContent",
                columns: "id_local INTEGER PRIMARY KEY, collection INTEGER, content, owningModule",
                rows: vec![vec![
                    Field::Integer(1),
                    Field::Integer(3),
                    text(r#"s = { { criteria = "cameraSN", operation = "==", value = "2000123", }, combine = "intersect", }"#),
                    text("ag.library.smart_collection"),
                ]],
            });
        });
        import(&mut l.s, &lr, json!({})).unwrap();
        let mut want: std::collections::BTreeMap<String, (String, String)> =
            given.iter().map(|(i, _, serial)| (format!("{i}.ARW"), (String::new(), serial.to_string()))).collect();
        // the catalog's Exif table has no row for it
        want.insert("11.ARW".into(), Default::default());
        want.insert("copy".into(), (String::new(), "2000123".into()));
        assert_eq!(serials(&l.s), want, "in a folder: {folder}");
        let album = l.s.catalog.albums().find(|a| a.name == "My D500").unwrap();
        assert!(album.is_smart());
        assert_eq!(l.s.catalog.album_photos(album.id).len(), 2, "the photo and its copy");
        // nothing opens the files for it, the list of camera bodies included
        l.s.execute("profiles.bodies", &json!({})).unwrap();
        assert_eq!(l.s.file_serials.asked(), 0, "in a folder: {folder}");
    }
}

/// Reading the original: Exif's number goes beside the catalog's and is the photo's from then on; without one the
/// catalog's stays.
#[test]
fn reading_the_original_keeps_the_serial_number_of_the_catalog_beside_exif_s() {
    let mut l = lib("serials-read");
    let lr = catalog_with(&l.root, "a", 4, |tables| {
        with_serials(tables, &[1, 2, 3].map(|i| (i, Some(text("2000123")))));
    });
    for i in 1..=4 {
        std::fs::write(l.root.join(format!("originals-a/Photos/{i}.ARW")), format!("original {i}")).unwrap();
    }
    import(&mut l.s, &lr, json!({})).unwrap();
    l.s.media.file_probe = Some(std::sync::Arc::new(|path: &str| {
        let (exif, maker) = match std::path::Path::new(path).file_name().and_then(|n| n.to_str()) {
            Some("1.ARW") => ("77", "2000123"),
            Some("2.ARW") => ("", "2000123"),
            Some("3.ARW") => ("", ""),
            _ => ("", "555"),
        };
        Ok(crate::media::ProbeInfo {
            format: "ARW".into(),
            width: 20,
            height: 10,
            content_hash: Some(path.into()),
            meta: lcc_catalog::Meta { camera_serial: exif.into(), maker_serial: maker.into(), ..Default::default() },
            ..Default::default()
        })
    }));
    l.s.execute("library.readOriginals", &json!({})).unwrap();
    let have = serials(&l.s);
    for (file, exif, maker, shown) in
        [("1.ARW", "77", "2000123", "77"), ("2.ARW", "", "2000123", "2000123"), ("3.ARW", "", "2000123", "2000123"), ("4.ARW", "", "555", "555")]
    {
        assert_eq!(have[file], (exif.into(), maker.into()), "{file}");
        let p = l.s.catalog.photos().find(|p| p.copy_of.is_none() && name(p) == file).unwrap();
        assert_eq!((p.meta.serial(), p.content_hash.is_some()), (shown, true), "{file}");
    }
}

/// Give the catalog's images the packets `packets` (image, then the attributes of its description).
fn with_packets(tables: &mut Vec<Table>, packets: &[(i64, &str)]) {
    let packet = |attrs: &str| {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:tiff="http://ns.adobe.com/tiff/1.0/" xmlns:exif="http://ns.adobe.com/exif/1.0/" xmlns:exifEX="http://cipa.jp/exif/1.0/" xmlns:aux="http://ns.adobe.com/exif/1.0/aux/" {attrs}><exif:ISOSpeedRatings><rdf:Seq><rdf:li>400</rdf:li></rdf:Seq></exif:ISOSpeedRatings><exif:Flash exif:Fired="True"/></rdf:Description></rdf:RDF></x:xmpmeta>"#
        )
    };
    tables.push(Table {
        name: "Adobe_AdditionalMetadata",
        columns: "id_local INTEGER PRIMARY KEY, image, xmp",
        rows: packets.iter().map(|(i, attrs)| vec![Field::Integer(*i), Field::Integer(*i), text(&packet(attrs))]).collect(),
    });
}

/// A Z 9 with a lens, as Lightroom's packet states them.
const Z9: &str = r#"tiff:Make="NIKON CORPORATION" tiff:Model="NIKON Z 9" aux:Lens="NIKKOR Z 24-120mm f/4 S" exifEX:LensMake="NIKON" exif:ExposureTime="1/250" exif:FNumber="56/10" exif:FocalLength="85/1" exif:ExposureBiasValue="-2/3""#;

/// [`Z9`]'s camera as the library names it, the same as from the file.
const Z9_LABEL: &str = "NIKON CORPORATION NIKON Z 9";

/// The camera, lens and exposure of a photo whose original can't be read yet are what the packet its catalog keeps says, in
/// both importers and on its virtual copy; what is no value is left out, and nothing opens the originals for it.
#[test]
fn a_photo_has_the_camera_lens_and_exposure_its_catalog_gives() {
    let long = |n: usize| "x".repeat(n);
    let named = |n: usize| format!(r#"tiff:Model="{}""#, long(n));
    let (at, over) = (named(256), named(257));
    let nothing =
        r#"tiff:Make=" " aux:Lens="0.0 mm f/0.0" exif:ExposureTime="0/0" exif:FNumber="0/10" exif:FocalLength="NaN" exif:ExposureBiasValue="inf""#;
    let packets = [
        (1, Z9),
        (2, nothing),
        (3, r#"exif:ExposureTime="-1/60" exif:FNumber="1e300" exif:FocalLength="1e300""#),
        (4, at.as_str()),
        (5, over.as_str()),
        (6, r#"tiff:Model="X-T10" aux:Lens="0.0 mm f/2.8""#),
    ];
    for folder in [true, false] {
        let mut l = lib("camera-given");
        if !folder {
            l.s = session();
        }
        let lr = catalog_with(&l.root, "a", 8, |tables| {
            // (a virtual copy of image 1 as well)
            with_serials(tables, &[(1, Some(text("2000123")))]);
            with_packets(tables, &packets);
            // (a name as cameras write them, which names a body where nothing else does)
            tables[2].rows[5][5] = text("_SA0006.ARW");
            tables.last_mut().unwrap().rows.push(vec![Field::Integer(7), Field::Integer(7), text("<x:xmpmeta tiff:Model=")]);
        });
        // a camera body with a default profile is no reason to open an original either
        l.s.body_profiles.insert("NIKON Z 9|2000123".into(), "lc".into());
        l.s.body_profiles.insert("X-T10|file:SA".into(), "lc".into());
        import(&mut l.s, &lr, json!({})).unwrap();
        let meta = |file: &str, copy: bool| {
            let p = l.s.catalog.photos().find(|p| p.copy_of.is_some() == copy && name(p) == file).unwrap();
            p.meta.clone()
        };
        for copy in [false, true] {
            let m = meta("1.ARW", copy);
            assert_eq!(
                (m.camera.as_str(), m.camera_make.as_str(), m.camera_model.as_str(), m.lens.as_str(), m.lens_make.as_str()),
                (Z9_LABEL, "NIKON CORPORATION", "NIKON Z 9", "NIKKOR Z 24-120mm f/4 S", "NIKON")
            );
            assert_eq!((m.shutter.as_str(), m.exposure_time), ("1/250", Some(1.0 / 250.0)));
            assert_eq!((m.aperture, m.focal_mm, m.iso), (Some(5.6), Some(85.0), Some(400)));
            assert_eq!((m.exposure_bias, m.flash), (Some(-2.0 / 3.0), Some(true)));
        }
        for file in ["2.ARW", "3.ARW", "7.ARW", "8.ARW"] {
            let m = meta(file, false);
            assert_eq!((m.camera, m.lens, m.shutter), (String::new(), String::new(), String::new()), "{file}");
            assert_eq!((m.exposure_time, m.aperture, m.focal_mm, m.exposure_bias), (None, None, None, None), "{file}");
        }
        assert_eq!((meta("4.ARW", false).camera, meta("5.ARW", false).camera_model), (long(256), long(256)));
        // (only the one text Lightroom has for a lens the camera knew nothing of is no name)
        assert_eq!(meta("_SA0006.ARW", false).lens, "0.0 mm f/2.8");
        assert_eq!((meta("_SA0006.ARW", false).camera.as_str(), meta("_SA0006.ARW", false).camera_make.as_str()), ("X-T10", ""));
        // which body it is, only the file says: none is listed but the two with a default, and none is asked for
        let bodies = l.s.execute("profiles.bodies", &json!({})).unwrap();
        assert!(bodies["bodies"].as_array().unwrap().iter().all(|b| b["photos"] == 0), "{bodies}");
        assert!(l.s.catalog.photos().all(|p| p.develop.profile.camera.is_empty() && crate::profile_bodies::key_of(p).is_none()));
        assert_eq!(l.s.file_serials.asked(), 0, "in a folder: {folder}");
    }
}

/// With its camera known, a raw's Custom white balance is Lightroom's own Kelvin and tint. Without, it can't be placed, and
/// the photo stays As Shot.
#[test]
fn a_custom_white_balance_is_kept_where_the_packet_names_the_camera() {
    for folder in [true, false] {
        let mut l = lib("camera-white");
        if !folder {
            l.s = session();
        }
        let lr = catalog_with(&l.root, "a", 3, |tables| {
            with_packets(tables, &[(1, Z9), (2, r#"tiff:Make="Nobody" tiff:Model="No Such Camera""#)]);
            tables[4].rows = (1..=3)
                .map(|i| vec![Field::Integer(i), Field::Integer(i), text(r#"s = { WhiteBalance = "Custom", Temperature = 4300, Tint = 12 }"#)])
                .collect();
        });
        import(&mut l.s, &lr, json!({})).unwrap();
        let white = |file: &str| l.s.catalog.photos().find(|p| name(p) == file).unwrap().develop.wb;
        let w = white("1.ARW");
        assert_eq!((w.mode, w.scale, w.temp, w.tint), (lcc_develop::WbMode::Custom, lcc_develop::WbScale::Kelvin, 4300.0, 12.0));
        for file in ["2.ARW", "3.ARW"] {
            assert_eq!(white(file).mode, lcc_develop::WbMode::AsShot, "{file}");
        }
    }
}

/// Importing again finds the photos as they are, and gives those imported before the packets were read for it no camera.
#[test]
fn importing_again_changes_no_camera() {
    for folder in [true, false] {
        for first_has_them in [true, false] {
            let mut l = lib("camera-again");
            if !folder {
                l.s = session();
            }
            let tables = |tables: &mut Vec<Table>| with_packets(tables, &[(1, Z9), (2, Z9)]);
            let plain = catalog(&l.root, "a", 2);
            if first_has_them {
                catalog_with(&l.root, "a", 2, tables);
            }
            import(&mut l.s, &plain, json!({})).unwrap();
            let lr = catalog_with(&l.root, "a", 2, tables);
            for update in [false, true] {
                let more = if folder { json!({"updateExisting": update, "confirmImport": true}) } else { json!({"updateExisting": update}) };
                let r = import(&mut l.s, &lr, more).unwrap();
                if folder && first_has_them {
                    assert_eq!((&r["added"], &r["updated"], &r["unchanged"]), (&json!(0), &json!(0), &json!(2)), "{r}");
                }
                let cameras: Vec<&str> = l.s.catalog.photos().map(|p| p.meta.camera.as_str()).collect();
                assert_eq!(cameras, [if first_has_them { Z9_LABEL } else { "" }; 2], "in a folder: {folder}, update: {update}");
            }
        }
    }
}

/// A photo that is in the library keeps what it has: importing again fills in no serial number, with Update Existing or
/// without, in both importers.
#[test]
fn importing_again_gives_no_serial_number_to_a_photo_that_is_there() {
    for folder in [true, false] {
        let mut l = lib("serials-again");
        if !folder {
            l.s = session();
        }
        let plain = catalog(&l.root, "a", 2);
        import(&mut l.s, &plain, json!({})).unwrap();
        let with_them = catalog_with(&l.root, "a", 2, |tables| {
            with_serials(tables, &[(1, Some(text("2000123"))), (2, Some(text("2000124")))]);
            tables[3].rows.truncate(2);
        });
        for update in [false, true] {
            // (the streamed import asks before it updates)
            let more = if folder { json!({"updateExisting": update, "confirmImport": true}) } else { json!({"updateExisting": update}) };
            let r = import(&mut l.s, &with_them, more).unwrap();
            assert_eq!(l.s.catalog.photos().count(), 2, "{r}");
            if folder {
                assert_eq!((&r["added"], &r["updated"], &r["unchanged"]), (&json!(0), &json!(0), &json!(2)), "{r}");
            }
            assert!(serials(&l.s).values().all(|(exif, maker)| exif.is_empty() && maker.is_empty()), "in a folder: {folder}, update: {update}");
        }
    }
}

#[test]
fn a_catalog_is_imported_and_said_so() {
    let mut l = lib("whole");
    let lr = catalog(&l.root, "a", 3);
    let r = import(&mut l.s, &lr, json!({})).unwrap();
    assert_eq!(paths(&l.s), ["1.ARW", "2.ARW", "3.ARW"]);
    let first = l.s.catalog.photos().next().unwrap().id.0;
    for (key, want) in [
        ("status", json!("complete")),
        ("added", json!(3)),
        ("updated", json!(0)),
        ("unchanged", json!(0)),
        ("skipped", json!(0)),
        ("albums", json!(1)),
        ("albumFolders", json!(1)),
        ("smartAlbums", json!(0)),
        ("stacks", json!(0)),
        ("firstPhoto", json!(first)),
        ("missingCount", json!(2)),
        ("originalsToRead", json!(3)),
        ("recorded", json!(true)),
        ("settingsWarnings", json!([])),
        ("settingsWarningsMore", json!(0)),
        ("exceptions", json!(0)),
        ("source", json!(lr.to_string_lossy())),
    ] {
        assert_eq!(r[key], want, "{key}: {r}");
    }
    assert!(r.get("failure").is_none() && r.get("rejected").is_none(), "{r}");
    let file = PathBuf::from(r["exceptionsFile"].as_str().unwrap());
    assert!(file.starts_with(l.root.join("lib")) && file.is_file(), "{file:?}");
    assert!(!l.root.join("lib/Interop/lightroom-index.json").exists(), "the older importer's index is not written");
    assert!(l.s.activity.list().is_empty(), "its row is gone");
    assert!(l.s.undo.is_empty(), "it is no undo step");

    // again: nothing is new, and each photo is said to be as it was
    let again = import(&mut l.s, &lr, json!({})).unwrap();
    assert_eq!(
        (&again["added"], &again["updated"], &again["unchanged"], &again["firstPhoto"]),
        (&json!(0), &json!(0), &json!(3), &Value::Null),
        "{again}"
    );
    // after the library was opened again, from what is stored
    drop(l.s);
    let mut s = open(&l.root);
    assert_eq!((paths(&s).len(), journal(&s), s.unfinished_imports().len()), (3, 2, 0));
    let third = import(&mut s, &lr, json!({})).unwrap();
    assert_eq!(third["unchanged"], json!(3), "{third}");
}

#[test]
fn what_could_not_be_read_is_in_the_result_and_what_is_wrong_with_the_catalog_heads_the_exceptions_file() {
    let mut l = lib("warnings");
    let lr = l.root.join("a.lrcat");
    let mut tables = crate::lightroom_fixture::one_photo(&l.root, "s = { }");
    // (a row of settings that is of no image)
    tables[4].rows.push(vec![Field::Integer(2), Field::Null, text("s = { Exposure2012 = 1 }")]);
    let packet = lcc_meta::write_xmp(&lcc_meta::Metadata::default(), Some(r#"{"light": "bright", "effects": {"clarity": 40}}"#));
    tables.push(Table {
        name: "Adobe_AdditionalMetadata",
        columns: "id_local INTEGER PRIMARY KEY, image, xmp",
        rows: vec![vec![Field::Integer(1), Field::Integer(1), text(&packet)]],
    });
    crate::lightroom_fixture::write(&lr, &tables);
    let r = import(&mut l.s, &lr, json!({})).unwrap();
    let warnings = r["warnings"].as_array().unwrap();
    assert!(warnings.iter().any(|w| w.as_str().unwrap().contains("Adobe_imageDevelopSettings: 1 record skipped")), "{r}");
    assert_eq!((r["settingsWarnings"].as_array().unwrap().len(), &r["settingsWarnings"][0]["photo"]), (1, &r["firstPhoto"]), "{r}");
    let file = std::fs::read_to_string(r["exceptionsFile"].as_str().unwrap()).unwrap();
    let lines: Vec<Value> = file.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(r["exceptions"], json!(lines.len()), "{r}");
    let head: Vec<Value> = warnings.iter().map(|w| json!({"type": "warning", "text": w})).collect();
    assert_eq!(lines[..head.len()], head[..], "{file}");
    assert!(lines.len() > head.len() && lines[head.len()..].iter().all(|l| l["type"] != "warning"), "{file}");
}

#[test]
fn how_far_it_is_counts_the_images_gone_past_also_when_it_goes_on() {
    let mut l = lib("passed");
    let lr = catalog(&l.root, "a", 5);
    let prepare = |s: &Session| {
        let (total, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
        super::job::Preparation::of(s, &lr).run(&AtomicBool::new(false), &total, &done).unwrap()
    };
    let mut seen = Vec::new();
    for (go_on, stop_after) in [(false, 1), (true, usize::MAX)] {
        let mut p = prepare(&l.s);
        let options = crate::import_run::RunOptions::default();
        let source = lr.to_string_lossy().into_owned();
        let mut run = if go_on {
            let id = l.s.unfinished_imports()[0].import;
            let again = crate::import_run::ContinueSource { stamp: p.stamp, update_existing: false, confirmed_source_changed: false };
            l.s.continue_import(id, again, options).unwrap()
        } else {
            let begin = crate::import_run::BeginSource {
                source,
                stamp: p.stamp,
                update_existing: false,
                started: p.started,
                labels: None,
                label_names: None,
            };
            l.s.begin_import(begin, options).unwrap()
        };
        run.set_chunk_rows(2);
        let (passed, stop) = (p.stream.passed(), AtomicBool::new(false));
        let mut steps = 0;
        let each = &mut |_: &crate::import_run::Progress| {
            seen.push(passed.load(std::sync::atomic::Ordering::Relaxed));
            steps += 1;
            stop.store(steps >= stop_after, std::sync::atomic::Ordering::Relaxed);
        };
        run.drive_until(&mut l.s, crate::import_turn::TurnHost::Frame, &mut p.stream, &stop, each).unwrap();
    }
    // (the first step of the one that goes on asks for nothing yet)
    let (first, on) = seen.split_at(2);
    assert_eq!((first, &on[..2]), (&[2, 0][..], &[4, 5][..]), "two, then from there: {seen:?}");
    assert!(on.iter().all(|n| *n <= 5) && on.is_sorted(), "{seen:?}");
}

#[test]
fn a_catalog_that_cannot_be_read_is_an_ordinary_error_and_leaves_no_record() {
    let mut l = lib("unread");
    let other = l.root.join("text.lrcat");
    std::fs::write(&other, "no catalog").unwrap();
    for path in [l.root.join("none.lrcat"), other] {
        let e = import(&mut l.s, &path, json!({})).unwrap_err();
        assert!(matches!(e, EngineError::BadParams { .. }), "{e:?}");
        assert_eq!(journal(&l.s), 0);
    }
    // with `startOver` the earlier one is still there
    let lr = catalog(&l.root, "a", 2);
    leave_unfinished(&mut l.s, &lr, false).unwrap();
    std::fs::write(&lr, "no catalog").unwrap();
    import(&mut l.s, &lr, json!({"onInterrupted": "startOver", "confirmDiscard": true})).unwrap_err();
    assert_eq!(l.s.unfinished_imports().len(), 1, "nothing was taken back for a catalog that can't be read");
}

#[test]
fn an_import_in_an_action_and_after_an_edit_in_progress_lands() {
    let mut l = lib("nested");
    let lr = catalog(&l.root, "a", 2);
    let steps = json!([{"command": IMPORT, "params": {"path": lr.to_string_lossy()}}]);
    l.s.execute("actions.save", &json!({"action": {"name": "Bring in", "steps": steps, "perPhoto": false}})).unwrap();
    l.s.execute("actions.play", &json!({"name": "Bring in"})).unwrap();
    assert_eq!(paths(&l.s).len(), 2);

    let id = l.s.catalog.photos().next().unwrap().id;
    l.s.selection = crate::Selection::single(id);
    l.s.begin_interaction("Exposure").unwrap();
    let mut d = (*l.s.develop_of(id).unwrap()).clone();
    d.light.exposure = 2.0;
    l.s.set_develop_silent(id, d.clone(), "Exposure").unwrap();
    let b = catalog(&l.root, "b", 1);
    import(&mut l.s, &b, json!({})).unwrap();
    assert!(l.s.interaction.is_none());
    assert_eq!(l.s.develop_of(id).unwrap().light.exposure, 2.0, "the edit is kept");
    assert_eq!(paths(&l.s).len(), 3);
}

#[test]
fn a_cancelled_preparation_is_no_import() {
    let mut l = lib("cancel");
    let lr = catalog(&l.root, "a", 2);
    let run = |cancel: bool| {
        let (total, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
        super::job::Preparation::of(&l.s, &lr).run(&AtomicBool::new(cancel), &total, &done)
    };
    assert!(matches!(run(true).err(), Some(EngineError::Cancelled(_))));
    assert!(run(false).is_ok());
    assert_eq!(journal(&l.s), 0);
    let _ = import(&mut l.s, &lr, json!({})).unwrap();
}

// ---- what it asks

#[test]
fn an_updating_import_asks_and_the_answer_goes_on() {
    let mut l = lib("update");
    let lr = catalog(&l.root, "a", 3);
    import(&mut l.s, &lr, json!({})).unwrap();
    let id = l.s.catalog.photos().next().unwrap().id;
    l.s.commit("Rate", Op::SetRating { id, rating: 1 }).unwrap();
    let ImportQuestion::Import { update_existing, source_photos, library_photos, space, source } =
        question(import(&mut l.s, &lr, json!({"updateExisting": true})))
    else {
        panic!("another question")
    };
    assert_eq!((update_existing, source_photos, library_photos, space.short), (true, 3, 3, false));
    assert_eq!(space.needed_bytes, 3 * 10 * 1024);
    assert_eq!(source, lr.to_string_lossy());
    assert_eq!(journal(&l.s), 1, "nothing ran");
    l.s.xmp.auto_write = true;
    let r = import(&mut l.s, &lr, json!({"updateExisting": true, "confirmImport": true})).unwrap();
    assert!(!l.root.join("originals-a/Photos/1.xmp").exists(), "nothing is written beside the originals");
    assert_eq!((l.s.catalog.photo(id).unwrap().rating, &r["updated"], &r["unchanged"]), (3, &json!(1), &json!(2)), "{r}");
    assert_eq!(r["firstPhoto"], json!(id.0));
}

#[test]
fn an_unfinished_import_is_listed_continued_and_done() {
    let mut l = lib("continue");
    let lr = catalog(&l.root, "a", 3);
    let id = leave_unfinished(&mut l.s, &lr, false).unwrap();
    let ImportQuestion::Unfinished { source, imports } = question(import(&mut l.s, &lr, json!({}))) else { panic!("another question") };
    assert_eq!((source, imports.len()), (lr.to_string_lossy().into_owned(), 1));
    assert_eq!(
        (imports[0].import, imports[0].kind, imports[0].state, imports[0].failure),
        (id, ImportKind::Import, UnfinishedState::Interrupted, None)
    );
    // it goes on as it began
    let e = import(&mut l.s, &lr, json!({"onInterrupted": "continue", "updateExisting": true})).unwrap_err();
    assert!(matches!(&e, EngineError::BadParams { msg, .. } if msg.contains("goes on as it began")), "{e:?}");
    for same in [json!({"onInterrupted": "continue"}), json!({"onInterrupted": "continue", "updateExisting": false})] {
        let r = import(&mut l.s, &lr, same).unwrap();
        assert_eq!(paths(&l.s).len(), 3, "{r}");
        // (the second call finds nothing unfinished and is a new import)
        assert_eq!(id_of(&r) == id, r["added"] == json!(3), "{r}");
    }
    assert_eq!(l.s.unfinished_imports().len(), 0);
}

#[test]
fn a_continued_update_does_not_ask_what_was_answered() {
    let mut l = lib("continue-update");
    let lr = catalog(&l.root, "a", 2);
    for said in [json!({"onInterrupted": "continue"}), json!({"onInterrupted": "continue", "updateExisting": true})] {
        // (an import is left once a photo of it has landed, so there must be one it changes)
        let there = l.s.catalog.photos().next().map(|p| p.id);
        if let Some(id) = there {
            l.s.commit("Rate", Op::SetRating { id, rating: 1 }).unwrap();
        }
        leave_unfinished(&mut l.s, &lr, true).unwrap();
        let r = import(&mut l.s, &lr, said).unwrap();
        assert_eq!(r["status"], "complete", "{r}");
    }
}

/// An album that was there gets a row of the import, but was not added by it; and the photo to show is one that can be shown.
#[test]
fn the_totals_count_what_was_added_and_name_a_photo_that_is_there() {
    let mut l = lib("totals");
    let lr = catalog(&l.root, "a", 3);
    crate::lightroom_catalog::import_with(&mut l.s, &lr, false, true).unwrap();
    let r = import(&mut l.s, &lr, json!({})).unwrap();
    assert_eq!((&r["albums"], &r["albumFolders"], &r["added"], &r["unchanged"]), (&json!(0), &json!(0), &json!(0), &json!(3)), "{r}");
    let rec = l.s.catalog.imports().values().next().unwrap();
    assert_eq!(rec.chunks.values().map(|rows| rows.albums.len()).sum::<usize>(), 2, "they have rows");

    let other = catalog(&l.root, "b", 3);
    let id = ImportId::from_hex(import(&mut l.s, &other, json!({})).unwrap()["import"].as_str().unwrap()).unwrap();
    let first = |s: &Session| super::report::Totals::of(&s.catalog, id).first_photo.map(PhotoId);
    let shown = first(&l.s).unwrap();
    l.s.commit("Delete", Op::SetDeleted { id: shown, deleted: true }).unwrap();
    assert!(first(&l.s).is_some_and(|next| next != shown && !l.s.catalog.photo(next).unwrap().deleted));
}

#[test]
fn a_changed_catalog_is_asked_about_before_it_is_read_and_goes_on_when_confirmed() {
    let mut l = lib("changed");
    let lr = catalog(&l.root, "a", 3);
    let id = leave_unfinished(&mut l.s, &lr, false).unwrap();
    touch(&lr);
    let q = question(import(&mut l.s, &lr, json!({"onInterrupted": "continue"})));
    assert_eq!(q, ImportQuestion::SourceChanged { import: id, source: lr.to_string_lossy().into() });
    let r = import(&mut l.s, &lr, json!({"onInterrupted": "continue", "confirmSourceChanged": true})).unwrap();
    assert_eq!((id_of(&r), &r["added"]), (id, &json!(3)), "{r}");
}

#[test]
fn starting_over_says_what_goes_and_then_begins_again() {
    let mut l = lib("again");
    let lr = catalog(&l.root, "a", 3);
    let id = stop_at(&mut l.s, &lr, 3);
    assert_eq!(paths(&l.s), ["1.ARW", "2.ARW"]);
    let first = l.s.catalog.photos().find(|p| name(p) == "1.ARW").unwrap().id;
    l.s.commit("Rate", Op::SetRating { id: first, rating: 1 }).unwrap();
    let ImportQuestion::Discard { import: asked, counts, .. } = question(import(&mut l.s, &lr, json!({"onInterrupted": "startOver"}))) else {
        panic!("another question")
    };
    assert_eq!((asked, counts.photos_to_remove, counts.photos_to_remove_changed_since), (id, 2, 1));
    assert_eq!(paths(&l.s).len(), 2, "nothing went");
    // (an update is asked about as well, before anything is taken back)
    let q = question(import(&mut l.s, &lr, json!({"onInterrupted": "startOver", "confirmDiscard": true, "updateExisting": true})));
    assert!(matches!(q, ImportQuestion::Import { .. }), "{q:?}");
    assert_eq!(paths(&l.s).len(), 2);
    let r = import(&mut l.s, &lr, json!({"onInterrupted": "startOver", "confirmDiscard": true})).unwrap();
    assert_ne!(id_of(&r), id);
    assert_eq!((paths(&l.s).len(), &r["added"], l.s.unfinished_imports().len()), (3, &json!(3), 0), "{r}");
    assert!(l.s.catalog.import(id).is_none(), "the one taken back has no record left");
}

/// A sidecar write set aside when the catalog tore doesn't keep an import from going on or from being taken back, though
/// both remove photos (an update replaces a record).
#[cfg(unix)]
#[test]
fn a_stuck_sidecar_write_does_not_keep_an_import_from_removing_photos() {
    use crate::sidecar_writer::stall;
    let (src, _lib, mut s) = crate::tests_library_state_files::used_library("import-stuck-sidecar");
    let lr = catalog(&src, "a", 2);
    import(&mut s, &lr, json!({})).unwrap();
    // (rated here, so that an updating import has a record to replace)
    let rate_one = |s: &mut Session, rating: u8| {
        let id = s.catalog.photos().find(|p| name(p) == "1.ARW").unwrap().id;
        s.commit("Rate", Op::SetRating { id, rating }).unwrap();
    };
    // an import that stops at its third image, with what it did before that in the library
    let stops = |s: &mut Session, lr: &Path, more: Value| {
        crate::lightroom_stream::refused::IMAGE.set(Some(3));
        let r = import(s, lr, more);
        crate::lightroom_stream::refused::IMAGE.set(None);
        assert_eq!(stopped(r).0, StoppedHow::Failed);
    };

    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.set_background_sidecar_writes(true);
    s.flush_sidecar_writes();
    s.set_sidecar_flush_limit(std::time::Duration::from_millis(100));
    let held = src.join("p0.xmp");
    let _ = std::fs::remove_file(&held);
    stall::hold(&held);
    let own = s.catalog.photos().find(|p| p.file_name == "p0.png").unwrap().id;
    s.selection.active = Some(own);
    s.execute("photo.rate", &json!({"ids": [own.0], "rating": 3})).unwrap();
    s.execute_fn("test.tear", crate::tests_torn::tearing).unwrap_err();
    s.settle_sidecar_writes().expect_err("the write is still stuck");

    let update = json!({"updateExisting": true, "confirmImport": true});
    // an update replaces records
    rate_one(&mut s, 1);
    let r = import(&mut s, &lr, update.clone()).unwrap();
    assert_ne!(r["updated"], json!(0), "{r}");
    // one that stopped after replacing, taken back: restores records
    rate_one(&mut s, 2);
    let more = catalog(&src, "a", 3);
    stops(&mut s, &more, update);
    import(&mut s, &more, json!({"onInterrupted": "startOver", "confirmDiscard": true})).unwrap();
    // one that stopped after adding, taken back: removes photos
    let other = catalog(&src, "b", 3);
    stops(&mut s, &other, json!({}));
    import(&mut s, &other, json!({"onInterrupted": "startOver", "confirmDiscard": true})).unwrap();
    assert_eq!(s.unfinished_imports().len(), 0);
    s.settle_sidecar_writes().expect_err("the write was stuck throughout");

    stall::release(&held);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while s.settle_sidecar_writes().is_err() {
        assert!(std::time::Instant::now() < until, "the released write was never taken in");
        std::thread::sleep(std::time::Duration::from_millis(10));
        s.poll_sidecar_writes();
    }
    s.set_background_sidecar_writes(false);
    s.close_library().unwrap();
}

/// The import of `lr` stopped at image `at`, which the library refuses.
fn stop_at(s: &mut Session, lr: &Path, at: i64) -> ImportId {
    // (the refused record has the id of a photo that is there: one of the user's, which `paths` leaves out)
    let id = s.catalog.alloc_photo_id();
    let mine = lcc_catalog::Photo::new(id, Source::File { path: "/mine/own.jpg".into() }, "own.jpg", "JPG", 30, 20, "2026-01-01T00:00:00");
    s.commit("Add", Op::AddPhoto { photo: Box::new(mine) }).unwrap();
    crate::lightroom_stream::refused::IMAGE.set(Some(at));
    let r = import(s, lr, json!({}));
    crate::lightroom_stream::refused::IMAGE.set(None);
    let (how, report, _) = stopped(r);
    assert_eq!((how, &report["failure"]), (StoppedHow::Failed, &json!("recordRejected")), "{report}");
    id_of(&report)
}

#[test]
fn a_refused_record_stops_the_import_which_goes_on_without_it() {
    for more in [json!({"skipRecord": {"phase": "masters", "sourceId": 3}}), json!({"onRejected": "skip"})] {
        let mut l = lib("rejected");
        // (one photo of the library's, whose id the refused record takes)
        let b = catalog(&l.root, "b", 1);
        import(&mut l.s, &b, json!({})).unwrap();
        let lr = catalog(&l.root, "a", 4);
        crate::lightroom_stream::refused::IMAGE.set(Some(3));
        let (how, report, msg) = stopped(import(&mut l.s, &lr, json!({})));
        assert_eq!(how, StoppedHow::Failed);
        assert_eq!((&report["status"], &report["added"]), (&json!("failed"), &json!(2)), "{report}");
        assert_eq!((&report["rejected"]["phase"], &report["rejected"]["sourceId"]), (&json!("masters"), &json!(3)), "{report}");
        assert!(report.get("unchanged").is_none(), "not known yet: {report}");
        assert!(msg.contains("\"sourceId\": 3") && msg.contains("continue"), "{msg}");
        // what the message says is what the next call takes
        let mut next = more.clone();
        next["onInterrupted"] = json!("continue");
        let r = import(&mut l.s, &lr, next).unwrap();
        crate::lightroom_stream::refused::IMAGE.set(None);
        assert_eq!((&r["added"], &r["skipped"], &r["thisRun"]["rejected"]), (&json!(3), &json!(1), &json!(1)), "{more}: {r}");
        assert_eq!((id_of(&r), &r["unchanged"]), (id_of(&report), &json!(0)));
    }
}

#[test]
fn a_full_drive_stops_the_import_and_says_so() {
    let mut l = lib("full");
    let lr = catalog(&l.root, "a", 3);
    // the points an import passes, on a library of its own
    let names = {
        let mut other = lib("full-ref");
        let same = catalog(&other.root, "a", 3);
        fault::start_listing();
        import(&mut other.s, &same, json!({})).unwrap();
        fault::take_passed()
    };
    let mut full = 0;
    for name in names.into_iter().collect::<std::collections::BTreeSet<_>>() {
        fault::arm_point(name, 0, Action::Full);
        let r = import(&mut l.s, &lr, json!({"onInterrupted": "startOver", "confirmDiscard": true}));
        fault::disarm_points();
        if let Err(EngineError::ImportStopped { report, msg, .. }) = &r
            && report["failure"] == json!("diskFull")
        {
            full += 1;
            assert!(msg.contains("drive is full"), "{msg}");
        }
        drop(l.s);
        l.s = open(&l.root);
    }
    assert!(full > 0, "one of them is a write");
}

#[test]
fn an_import_of_another_catalog_stands_in_the_way_until_it_is_forgotten() {
    let mut l = lib("other");
    let (a, b) = (catalog(&l.root, "a", 3), catalog(&l.root, "b", 2));
    let id = stop_at(&mut l.s, &a, 3);
    for more in [json!({}), json!({"onInterrupted": "continue"}), json!({"onInterrupted": "startOver", "confirmDiscard": true})] {
        let q = question(import(&mut l.s, &b, more.clone()));
        assert!(
            matches!(&q, ImportQuestion::Unfinished { source, imports } if *source == b.to_string_lossy() && imports[0].import == id
            && imports[0].state == UnfinishedState::Failed && imports[0].failure == Some(FailKind::RecordRejected)),
            "{more}: {q:?}"
        );
    }
    let r = l.s.execute(FORGET, &json!({"import": id.to_string()})).unwrap();
    assert_eq!((&r["import"], &r["source"]), (&json!(id.to_string()), &json!(a.to_string_lossy())), "{r}");
    assert!(Path::new(r["exceptionsFile"].as_str().unwrap()).is_file() && r.get("startOverLeft").is_none(), "{r}");
    assert_eq!(paths(&l.s).len(), 2, "what it brought in stays");
    assert_eq!(import(&mut l.s, &b, json!({})).unwrap()["added"], json!(2));
    for cmd in [START_OVER, FORGET] {
        let e = l.s.execute(cmd, &json!({"import": id.to_string()})).unwrap_err();
        assert!(e.to_string().contains("was forgotten"), "{cmd}: {e}");
        let done = l.s.catalog.imports().keys().find(|other| **other != id).unwrap().to_string();
        let e = l.s.execute(cmd, &json!({"import": done})).unwrap_err();
        assert!(e.to_string().contains("is complete"), "{cmd}: {e}");
    }
}

/// Begin to take `id` back, and leave it once the library knows.
fn begin_over(s: &mut Session, id: ImportId) {
    let mut run = s.begin_start_over(id, true).unwrap();
    while s.catalog.import(id).unwrap().header.kind == ImportKind::Import {
        let _ = run.step(s, crate::import_turn::TurnHost::Frame);
    }
}

#[test]
fn an_import_is_taken_back_by_its_id() {
    let mut l = lib("over");
    let lr = catalog(&l.root, "a", 3);
    let id = stop_at(&mut l.s, &lr, 3).to_string();
    let q = question(l.s.execute(START_OVER, &json!({"import": id})));
    assert!(matches!(&q, ImportQuestion::Discard { counts, .. } if counts.photos_to_remove == 2), "{q:?}");
    // stopped on the way, it goes on without a second question, and can't be forgotten meanwhile
    begin_over(&mut l.s, ImportId::from_hex(&id).unwrap());
    let e = l.s.execute(FORGET, &json!({"import": id})).unwrap_err();
    assert!(e.to_string().contains("being taken back"), "{e}");
    let r = l.s.execute(START_OVER, &json!({"import": id})).unwrap();
    assert_eq!((&r["status"], paths(&l.s).len()), (&json!("complete"), 0), "{r}");
    assert!(r["thisRun"].is_object() && r["result"].is_object(), "{r}");
    let e = l.s.execute(START_OVER, &json!({"import": id, "confirmDiscard": true})).unwrap_err();
    assert!(e.to_string().contains("there is no import"), "{e}");
}

#[test]
fn a_new_import_goes_on_with_a_start_over_that_was_begun() {
    let mut l = lib("over-begun");
    let lr = catalog(&l.root, "a", 3);
    let id = stop_at(&mut l.s, &lr, 3);
    begin_over(&mut l.s, id);
    let q = question(import(&mut l.s, &lr, json!({"onInterrupted": "continue"})));
    assert!(matches!(&q, ImportQuestion::Unfinished { imports, .. } if imports[0].kind == ImportKind::StartOver), "{q:?}");
    let r = import(&mut l.s, &lr, json!({"onInterrupted": "startOver"})).unwrap();
    assert_eq!((&r["added"], paths(&l.s).len()), (&json!(3), 3), "{r}");
}

/// A library whose folder can't be locked: `catalog.lock` is no file.
fn unlockable(tag: &str) -> Lib {
    let root = lcc_testkit::TempDir::new(&format!("lcc-lrimport-{tag}"));
    drop(open(&root));
    let lock = root.join("lib").join("catalog.lock");
    let _ = std::fs::remove_file(&lock);
    std::fs::create_dir(&lock).unwrap();
    let s = open(&root);
    assert!(s.library_lock_unsupported());
    Lib { root, s }
}

#[test]
fn a_library_that_cannot_be_locked_is_asked_about_first_by_all_three() {
    let mut l = unlockable("unlocked");
    let lr = catalog(&l.root, "a", 3);
    let id = leave_unfinished(&mut l.s, &lr, false).unwrap().to_string();
    let library = l.root.join("lib").to_string_lossy().into_owned();
    let (one, all) = (json!({"import": id}), with(&lr, json!({"onInterrupted": "continue"})));
    for (cmd, params) in [(IMPORT, &all), (START_OVER, &one), (FORGET, &one)] {
        assert_eq!(question(l.s.execute(cmd, params)), ImportQuestion::NotLive { library: library.clone() }, "{cmd}");
    }
    let mut yes = one;
    yes["confirmNotLive"] = json!(true);
    assert!(matches!(question(l.s.execute(START_OVER, &yes)), ImportQuestion::Discard { .. }));
    l.s.execute(FORGET, &yes).unwrap();
    import(&mut l.s, &lr, json!({"confirmNotLive": true})).unwrap();
}

// ---- the import in one step

#[test]
fn a_session_without_a_folder_imports_in_one_step_and_refuses_what_that_has_not() {
    let root = lcc_testkit::TempDir::new("lcc-lrimport-memory");
    let lr = catalog(&root, "a", 2);
    let mut s = session();
    for key in STREAMED_ONLY {
        let value = match key {
            "onInterrupted" => json!("ask"),
            "onRejected" => json!("stop"),
            "skipRecord" => json!({"phase": "masters", "sourceId": 1}),
            _ => json!(false),
        };
        let e = import(&mut s, &lr, json!({key: value})).unwrap_err();
        assert!(matches!(&e, EngineError::BadParams { msg, .. } if msg.contains(key) && msg.contains("one step")), "{key}: {e:?}");
    }
    assert_eq!(s.catalog.photos().count(), 0);
    let r = import(&mut s, &lr, json!({"onInterrupted": null, "readOriginalsLater": true})).unwrap();
    assert_eq!((&r["photos"], s.catalog.photos().count()), (&json!(2), 2), "{r}");
    for cmd in [START_OVER, FORGET] {
        assert!(s.execute(cmd, &json!({"import": "0".repeat(32)})).is_err());
    }
}

#[test]
fn an_import_in_one_step_waits_for_an_unfinished_one() {
    let mut l = lib("one-step");
    let lr = catalog(&l.root, "a", 2);
    let id = leave_unfinished(&mut l.s, &lr, false).unwrap();
    let c1 = l.root.join("c1.cocatalogdb");
    std::fs::write(&c1, "x").unwrap();
    let e = import(&mut l.s, &c1, json!({"confirmImport": true})).unwrap_err();
    assert!(e.to_string().contains("Capture One") && e.to_string().contains("confirmImport"), "{e}");
    let q = question(import(&mut l.s, &c1, json!({})));
    assert!(matches!(&q, ImportQuestion::Unfinished { source, imports } if *source == c1.to_string_lossy() && imports[0].import == id), "{q:?}");
    // and one that was prepared before the other began does not land
    l.s.execute(FORGET, &json!({"import": id.to_string()})).unwrap();
    let mut job = crate::lightroom_job::LightroomJob::new(&mut l.s, lr.clone(), false).unwrap();
    let prepared = job.prepare(&std::sync::Arc::new(AtomicBool::new(false))).unwrap();
    leave_unfinished(&mut l.s, &lr, false).unwrap();
    let r = l.s.execute_fn(IMPORT, |s| crate::lightroom_job::commit_prepared(s, prepared).map(|_| Value::Null));
    assert!(matches!(question(r), ImportQuestion::Unfinished { .. }));
    assert!(!l.root.join("lib/Interop/lightroom-index.json").exists(), "nothing of it was written");
}

/// An action may have been written by an agent: it may continue an unfinished import, not take it back or give it up.
#[test]
fn a_played_action_can_t_take_back_or_give_up_an_unfinished_import() {
    let mut l = lib("action-refused");
    let lr = catalog(&l.root, "a", 3);
    let id = leave_unfinished(&mut l.s, &lr, false).unwrap().to_string();
    let path = lr.to_string_lossy().into_owned();
    for (command, params) in [
        (START_OVER, json!({"import": id, "confirmDiscard": true})),
        (FORGET, json!({"import": id})),
        (IMPORT, json!({"path": path, "onInterrupted": "startOver", "confirmDiscard": true})),
    ] {
        let action = json!({"name": "End it", "steps": [{"command": command, "params": params}], "perPhoto": false});
        l.s.execute("actions.save", &json!({"action": action})).unwrap();
        let e = l.s.execute("actions.play", &json!({"name": "End it"})).unwrap_err();
        assert!(e.to_string().contains("an action can't do"), "{command}: {e}");
        assert_eq!(l.s.unfinished_imports().len(), 1, "{command}: it is still there");
    }
    let go_on = json!({"command": IMPORT, "params": {"path": path, "onInterrupted": "continue"}});
    l.s.execute("actions.save", &json!({"action": {"name": "Go on", "steps": [go_on], "perPhoto": false}})).unwrap();
    l.s.execute("actions.play", &json!({"name": "Go on"})).unwrap();
    assert!(l.s.unfinished_imports().is_empty());
}

// ---- the job, as a window drives it

/// The import of `lr` up to where the library would change.
fn ready(s: &mut Session, lr: &Path, more: Value) -> (job::Order, job::Prepared) {
    let request = Request::parse(&with(lr, more)).unwrap();
    let Ok(job::Asked::Go(order)) = job::Order::of(s, request) else { panic!("asked") };
    let prepared = order.preparation(s).run(&AtomicBool::new(false), &AtomicUsize::new(0), &AtomicUsize::new(0)).unwrap();
    (order, prepared)
}

fn done(s: &mut Session, job: &mut job::Job, mut each: impl FnMut(&Session, &job::Job)) -> Result<Value> {
    for _ in 0..10_000 {
        match job.step(s, crate::import_turn::TurnHost::Frame) {
            job::JobStep::Done(result) => return result,
            job::JobStep::Waits(_) => panic!("nothing to wait for"),
            job::JobStep::Working => each(s, job),
        }
    }
    panic!("it does not end")
}

/// The catalog is written between the first look at it and the read: what was said before the look is not a yes to that.
#[test]
fn a_catalog_that_changes_before_it_is_read_is_asked_about_when_the_run_begins() {
    let mut l = lib("changed-late");
    let lr = catalog(&l.root, "a", 3);
    let id = leave_unfinished(&mut l.s, &lr, false).unwrap();
    let request = Request::parse(&with(&lr, json!({"onInterrupted": "continue"}))).unwrap();
    let Ok(job::Asked::Go(order)) = job::Order::of(&mut l.s, request) else { panic!("asked") };
    touch(&lr);
    let prepared = order.preparation(&l.s).run(&AtomicBool::new(false), &AtomicUsize::new(0), &AtomicUsize::new(0)).unwrap();
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let Err(e) = order.begin(&mut l.s, prepared, cancel) else { panic!("it began") };
    assert_eq!(question(Err(e)), ImportQuestion::SourceChanged { import: id, source: lr.to_string_lossy().into() });
}

#[test]
fn a_cancelled_job_stops_between_two_turns() {
    let mut l = lib("job-cancel");
    let lr = catalog(&l.root, "a", 6);
    let (order, prepared) = ready(&mut l.s, &lr, json!({}));
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let mut job = order.begin(&mut l.s, prepared, cancel.clone()).unwrap();
    let stop = cancel.clone();
    let r = done(&mut l.s, &mut job, |s, _| {
        if s.catalog.photos().count() > 0 {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    });
    let (how, ..) = stopped(r);
    assert_eq!((how, l.s.unfinished_imports().len()), (StoppedHow::Cancelled, 1));
}

/// Starting over: the new import begins only once the old one is taken back whole.
#[test]
fn a_take_back_that_stops_does_not_let_the_new_import_begin() {
    let mut l = lib("over-cancel");
    let lr = catalog(&l.root, "a", 3);
    let id = leave_unfinished(&mut l.s, &lr, false).unwrap();
    let (order, prepared) = ready(&mut l.s, &lr, json!({"onInterrupted": "startOver", "confirmDiscard": true}));
    let mut job = order.begin(&mut l.s, prepared, std::sync::Arc::new(AtomicBool::new(true))).unwrap();
    let (how, _, message) = stopped(done(&mut l.s, &mut job, |_, _| {}));
    assert!(message.contains("The new import did not begin"), "{message}");
    let left = l.s.unfinished_imports();
    assert_eq!((how, left.len(), left[0].import), (StoppedHow::Cancelled, 1, id));
}

/// Whatever goes wrong at any point of starting over (a full drive, a panic), the library opens again and the catalog can
/// still be imported whole.
#[test]
fn starting_over_survives_a_fault_at_every_point() {
    let start = json!({"onInterrupted": "startOver", "confirmDiscard": true});
    let points = {
        let mut l = lib("points");
        let lr = catalog(&l.root, "a", 3);
        leave_unfinished(&mut l.s, &lr, false).unwrap();
        fault::start_listing();
        import(&mut l.s, &lr, start.clone()).unwrap();
        fault::take_passed().into_iter().collect::<std::collections::BTreeSet<_>>()
    };
    assert!(!points.is_empty());
    for point in points {
        for action in [Action::Full, Action::Panic] {
            let mut l = lib("fault");
            let lr = catalog(&l.root, "a", 3);
            leave_unfinished(&mut l.s, &lr, false).unwrap();
            fault::arm_point(point, 0, action);
            let _ = import(&mut l.s, &lr, start.clone());
            fault::disarm_points();
            let Lib { root, s } = l;
            drop(s);
            let mut s = open(&root);
            let again = if s.unfinished_imports().is_empty() { json!({}) } else { start.clone() };
            import(&mut s, &lr, again).unwrap_or_else(|e| panic!("{point} {action:?}: {e}"));
            assert!(s.unfinished_imports().is_empty(), "{point} {action:?}");
            assert_eq!(paths(&s), ["1.ARW", "2.ARW", "3.ARW"], "{point} {action:?}");
        }
    }
}

const KILLED_CHILD: &str = "lightroom_import::tests::child_that_ends_while_starting_over";

/// The process ends between taking the old import back and beginning the new one (each of the two has kill tests of its
/// own): the library opens again, and the catalog can still be imported whole.
#[test]
fn starting_over_survives_the_process_ending_between_the_two() {
    let listed = |run: &dyn Fn(&mut Session, &Path, ImportId)| {
        let mut l = lib("kill-points");
        let lr = catalog(&l.root, "a", 3);
        let id = leave_unfinished(&mut l.s, &lr, false).unwrap();
        fault::start_listing();
        run(&mut l.s, &lr, id);
        fault::take_passed()
    };
    let start = json!({"onInterrupted": "startOver", "confirmDiscard": true});
    let both = listed(&|s, lr, _| drop(import(s, lr, start.clone()).unwrap()));
    let back = listed(&|s, _, id| drop(s.execute(START_OVER, &json!({"import": id.to_string(), "confirmDiscard": true})).unwrap()));
    let end = back.len();
    assert!(end >= 2 && both.len() > end + 1 && both[..end] == back[..], "{back:?}\n{both:?}");
    // the last two passes of the take-back, and the first two after it
    for at in end - 2..end + 2 {
        let point = both[at];
        let nth = both[..at].iter().filter(|p| **p == point).count().to_string();
        let mut l = lib("kill");
        let lr = catalog(&l.root, "a", 3);
        leave_unfinished(&mut l.s, &lr, false).unwrap();
        let Lib { root, s } = l;
        drop(s);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", KILLED_CHILD, "--ignored", "--test-threads=1"])
            .env("LRIMPORT_KILL_DIR", &*root)
            .env("LRIMPORT_KILL_POINT", point)
            .env("LRIMPORT_KILL_NTH", &nth)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        // (101 is a failed test: the child got past the point)
        assert!(!status.success() && status.code() != Some(101), "{point} {nth}: {status}");
        let mut s = open(&root);
        let again = if s.unfinished_imports().is_empty() { json!({}) } else { start.clone() };
        import(&mut s, &lr, again).unwrap_or_else(|e| panic!("{point} {nth}: {e}"));
        assert!(s.unfinished_imports().is_empty(), "{point} {nth}");
        assert_eq!(paths(&s), ["1.ARW", "2.ARW", "3.ARW"], "{point} {nth}");
    }
}

#[test]
#[ignore = "the child of starting_over_survives_the_process_ending_between_the_two"]
fn child_that_ends_while_starting_over() {
    let var = |name| std::env::var(name).ok();
    let (Some(root), Some(point), Some(nth)) = (var("LRIMPORT_KILL_DIR"), var("LRIMPORT_KILL_POINT"), var("LRIMPORT_KILL_NTH")) else {
        return;
    };
    let root = PathBuf::from(root);
    let mut s = open(&root);
    fault::arm_point(Box::leak(point.into_boxed_str()), nth.parse().unwrap(), Action::Abort);
    let out = import(&mut s, &root.join("a.lrcat"), json!({"onInterrupted": "startOver", "confirmDiscard": true}));
    panic!("the process was to end at the point, and the import returned {out:?}");
}

/// Taking an import back changes photos, and with automatic writing on that must not reach the sidecars: they lie beside
/// the originals, where Lightroom reads them.
#[test]
fn starting_over_writes_no_sidecar_with_automatic_writing_on() {
    let mut l = lib("over-sidecars");
    let lr = catalog(&l.root, "a", 3);
    import(&mut l.s, &lr, json!({})).unwrap();
    // (until its original has been read, automatic writing leaves a photo's sidecar alone anyway)
    l.s.media.file_probe = Some(std::sync::Arc::new(|path: &str| {
        Ok(crate::media::ProbeInfo { format: "ARW".into(), width: 20, height: 10, content_hash: Some(path.into()), ..Default::default() })
    }));
    l.s.execute("library.readOriginals", &json!({})).unwrap();
    let id = l.s.catalog.photos().find(|p| name(p) == "1.ARW").unwrap().id;
    l.s.commit("Rate", Op::SetRating { id, rating: 1 }).unwrap();
    let again = leave_unfinished(&mut l.s, &lr, true).unwrap();
    let sidecars = || {
        let dir = l.root.join("originals-a/Photos");
        std::fs::read_dir(dir).unwrap().filter_map(|e| Some(e.ok()?.path())).filter(|p| p.extension().is_some_and(|x| x == "xmp")).count()
    };
    let before = sidecars();
    l.s.xmp.auto_write = true;
    assert_eq!(l.s.catalog.photo(id).unwrap().rating, 3, "the unfinished import changed it");
    l.s.execute(START_OVER, &json!({"import": again.to_string(), "confirmDiscard": true})).unwrap();
    assert_eq!(l.s.catalog.photo(id).unwrap().rating, 1, "and taking it back did again");
    l.s.flush_sidecar_writes();
    assert_eq!(sidecars(), before);
    // (and a change of the user's own does write one: the sidecars here are not out of its reach)
    l.s.execute("photo.rate", &json!({"ids": [id.0], "rating": 2})).unwrap();
    l.s.flush_sidecar_writes();
    assert_eq!(sidecars(), before + 1);
}

// ---- which library photo an image is, for the publish import

#[test]
fn the_recorded_photo_of_an_image_is_the_newest_row_s() {
    let mut l = lib("recorded");
    let lr = catalog(&l.root, "a", 2);
    import(&mut l.s, &lr, json!({})).unwrap();
    let by = crate::lightroom_stream::photos_by_identity(&l.s.catalog, None);
    let mut ids: Vec<PhotoId> = by.values().flatten().copied().collect();
    ids.sort();
    assert_eq!(ids, l.s.catalog.photos().map(|p| p.id).collect::<Vec<_>>());
    let only = *l.s.catalog.imports().keys().next().unwrap();
    assert!(crate::lightroom_stream::photos_by_identity(&l.s.catalog, Some(only)).is_empty());
}

/// A copy of a catalog, with its files elsewhere, has the same identities: importing the first again still finds its own
/// photos, virtual copies too, which no path fallback would.
#[test]
fn a_copy_of_a_catalog_does_not_hide_the_virtual_copies_of_the_first() {
    let mut l = lib("two-of-a");
    let with_copy = |tables: &mut Vec<Table>| {
        let mut copy = tables[3].rows[0].clone();
        copy[0] = Field::Integer(9);
        copy[1] = text("a-copy-9");
        copy[5] = Field::Integer(1);
        tables[3].rows.push(copy);
    };
    let first = catalog_with(&l.root, "a", 2, with_copy);
    let second = catalog_with(&l.root.join("moved"), "a", 2, with_copy);
    import(&mut l.s, &first, json!({})).unwrap();
    import(&mut l.s, &second, json!({})).unwrap();
    assert_eq!(l.s.catalog.photos().count(), 6);
    assert_eq!(import(&mut l.s, &first, json!({})).unwrap()["added"], json!(0));
    assert_eq!(l.s.catalog.photos().count(), 6);
    let data = crate::lightroom_catalog::read(&first).unwrap();
    let map = crate::lightroom_publish::photo_map(&l.s, &data).unwrap();
    let copy = map.get(&9).and_then(|id| l.s.catalog.photo(*id)).expect("the copy is found");
    assert_eq!(copy.copy_of, map.get(&1).copied());
}

/// (a copy has its master's path, so nothing but the import's record says which photo it is)
#[test]
fn the_publish_import_knows_a_virtual_copy_by_what_the_import_recorded() {
    let mut l = lib("published-copy");
    let lr = catalog_with(&l.root, "a", 2, |tables| {
        let mut copy = tables[3].rows[0].clone();
        copy[0] = Field::Integer(9);
        copy[1] = text("a-copy-9");
        copy[5] = Field::Integer(1);
        tables[3].rows.push(copy);
    });
    import(&mut l.s, &lr, json!({})).unwrap();
    let data = crate::lightroom_catalog::read(&lr).unwrap();
    let map = crate::lightroom_publish::photo_map(&l.s, &data).unwrap();
    let copy = l.s.catalog.photos().find(|p| p.copy_of.is_some()).unwrap();
    assert_eq!((map.len(), map.get(&9), copy.copy_of), (3, Some(&copy.id), map.get(&1).copied()), "{map:?}");
}

/// The checkpoints that `f` makes, but for the first `skip`: which one is the last.
fn last_checkpoint(f: impl FnOnce()) -> usize {
    fault::start_listing();
    f();
    fault::take_passed().iter().filter(|p| **p == "checkpoint.before-commit").count() - 1
}

/// The last save fails: all of the import is there and there is nothing to continue, and the report says so.
#[test]
fn an_import_whose_last_save_fails_says_that_it_is_done_and_not_saved() {
    let last = {
        let mut l = lib("unsaved-count");
        let lr = catalog(&l.root, "a", 3);
        last_checkpoint(|| assert_eq!(import(&mut l.s, &lr, json!({})).unwrap()["unsaved"], json!(false)))
    };
    let mut l = lib("unsaved");
    let lr = catalog(&l.root, "a", 3);
    fault::arm_point("checkpoint.before-commit", last, Action::Full);
    let (how, report, msg) = stopped(import(&mut l.s, &lr, json!({})));
    fault::disarm_points();
    assert_eq!(
        (how, &report["status"], &report["unsaved"], &report["added"]),
        (StoppedHow::Failed, &json!("failed"), &json!(true), &json!(3)),
        "{report}"
    );
    assert!(msg.contains("nothing to continue") && !msg.contains("onInterrupted"), "{msg}");
    // it is as the message says: saved once it can be, and over
    l.s.persist().unwrap();
    drop(l.s);
    let s = open(&l.root);
    assert_eq!((paths(&s).len(), s.unfinished_imports().len()), (3, 0));

    // one that stops before the end is not that
    let mut l = lib("not-unsaved");
    let lr = catalog(&l.root, "a", 3);
    fault::arm_point("checkpoint.before-commit", last - 1, Action::Full);
    let (_, report, msg) = stopped(import(&mut l.s, &lr, json!({})));
    fault::disarm_points();
    assert_eq!((&report["unsaved"], &report["recorded"]), (&json!(false), &json!(true)), "{report}");
    assert!(msg.contains("onInterrupted"), "{msg}");
}

#[test]
fn a_taking_back_whose_last_save_fails_says_that_it_is_done_and_not_saved() {
    let made = |tag: &str| {
        let mut l = lib(tag);
        let lr = catalog(&l.root, "a", 4);
        let id = stop_at(&mut l.s, &lr, 4).to_string();
        (l, json!({"import": id, "confirmDiscard": true}))
    };
    let last = {
        let (mut l, params) = made("over-unsaved-count");
        last_checkpoint(|| {
            let r = l.s.execute(START_OVER, &params).unwrap();
            assert_eq!((&r["unsaved"], &r["result"]["removed"]), (&json!(false), &json!(3)), "{r}");
        })
    };
    let (mut l, params) = made("over-unsaved");
    fault::arm_point("checkpoint.before-commit", last, Action::Full);
    let (how, report, msg) = stopped(l.s.execute(START_OVER, &params));
    fault::disarm_points();
    assert_eq!((how, &report["status"], &report["unsaved"]), (StoppedHow::Failed, &json!("failed"), &json!(true)), "{report}");
    assert!(msg.contains("nothing to continue"), "{msg}");
    l.s.persist().unwrap();
    drop(l.s);
    let s = open(&l.root);
    assert_eq!((paths(&s).len(), journal(&s)), (0, 0));

    let (mut l, params) = made("over-not-unsaved");
    fault::arm_point("checkpoint.before-commit", 1, Action::Full);
    let (_, report, _) = stopped(l.s.execute(START_OVER, &params));
    fault::disarm_points();
    assert_eq!(report["unsaved"], json!(false), "{report}");
}

/// What changes photos beside an import that is not over makes them count as changed since: it waits, or says why it can't.
#[test]
fn originals_are_not_read_and_no_catalog_is_merged_while_an_import_is_not_over() {
    let mut l = lib("beside");
    let other = {
        let mut o = lib("beside-other");
        let b = catalog(&o.root, "b", 2);
        import(&mut o.s, &b, json!({})).unwrap();
        o.s.close_library().unwrap();
        // (the program that had it open is gone, and its hold on the library with it)
        let Lib { root, s } = o;
        drop(s);
        root
    };
    let entry = other.join("lib");
    let merge = json!({"path": entry.to_string_lossy()});
    let lr = catalog(&l.root, "a", 3);
    let id = stop_at(&mut l.s, &lr, 3);
    let before = l.s.catalog.len();
    let e = l.s.execute("library.readOriginals", &json!({})).unwrap_err().to_string();
    assert!(e.contains("library.forgetImport") && e.contains("library.startOverImport"), "{e}");
    assert!(matches!(question(l.s.execute("catalog.import", &merge)), ImportQuestion::Unfinished { imports, .. } if imports[0].import == id));
    assert_eq!(l.s.catalog.len(), before);
    // (looking at what it would do is no change)
    assert!(l.s.execute("catalog.import", &json!({"path": entry.to_string_lossy(), "preview": true})).is_ok());
    l.s.execute(FORGET, &json!({"import": id.to_string()})).unwrap();
    l.s.execute("library.readOriginals", &json!({})).unwrap();
    l.s.execute("catalog.import", &merge).unwrap();
    assert_eq!(l.s.catalog.len(), before + 2);
}

#[test]
fn an_unfinished_import_without_a_source_is_still_named() {
    let blocking = crate::import_question::UnfinishedImport {
        import: ImportId(7),
        source: String::new(),
        kind: lcc_catalog::imports::ImportKind::Import,
        state: UnfinishedState::Damaged,
        failure: None,
    };
    assert!(blocking.text().contains("name can't be read"), "{}", blocking.text());
}

/// A record made from the catalog alone is named as a read file is, so reading its original later changes nothing and
/// rules on the format match it.
#[test]
fn a_catalog_only_record_has_the_format_a_read_file_gets() {
    let mut l = lib("format-names");
    let lr = catalog_with(&l.root, "f", 3, |t| {
        for (i, (file, ext, format)) in [("1.RAF", "RAF", "RAW"), ("2.jpg", "jpg", "JPG"), ("3.tif", "tif", "TIFF")].iter().enumerate() {
            t[2].rows[i][3] = text(ext);
            t[2].rows[i][5] = text(file);
            t[3].rows[i][2] = text(format);
        }
    });
    import(&mut l.s, &lr, json!({})).unwrap();
    let mut got: Vec<(String, String, bool)> =
        l.s.catalog.photos().map(|p| (p.file_name.clone(), p.format.clone(), p.kind == lcc_catalog::MediaKind::Raw)).collect();
    got.sort();
    assert_eq!(got, [("1.RAF".into(), "RAF".into(), true), ("2.jpg".into(), "JPEG".into(), false), ("3.tif".into(), "TIF".into(), false)]);
}

#[test]
fn an_import_into_an_empty_library_reports_the_label_names_it_took_on_and_files_are_written_with_them() {
    let mut l = lib("label-names");
    let german = catalog_with(&l.root, "german", 3, |t| label_photos(t, &["Rot", "Lila"]));
    let report = import(&mut l.s, &german, json!({})).unwrap();
    let told = ["Rot", "Gelb", "Grün", "Blau", "Lila"];
    let names: Vec<&str> = report["labelNames"].as_array().unwrap().iter().map(|n| n["name"].as_str().unwrap()).collect();
    assert_eq!(names, told, "{report}");
    assert_eq!(report["labelNames"][4]["label"], "purple");

    // the original that is there, labelled afterwards
    let id = l.s.catalog.photos().find(|p| name(p) == "1.ARW").unwrap().id;
    l.s.execute("photo.label", &json!({"ids": [id.0], "label": "green"})).unwrap();
    l.s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    l.s.execute("photo.saveMetadataToFile", &json!({"ids": [id.0]})).unwrap();
    let sidecar = std::fs::read_to_string(l.root.join("originals-german/Photos/1.xmp")).unwrap();
    assert!(sidecar.contains("Grün") && !sidecar.contains("Green"), "{sidecar}");

    // another one changes no names, and says nothing about them
    let french = catalog_with(&l.root, "french", 1, |t| label_photos(t, &["Rouge"]));
    let report = import(&mut l.s, &french, json!({})).unwrap();
    assert_eq!(report.get("labelNames"), None, "{report}");
}
