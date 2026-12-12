//! Reading the source colour of photos already in the library (`photo.readSourceColour`, `sourceColour.pump`): the
//! state lives in the photos' own metadata, a file that can't be read is tried again, a reader that learns more reads
//! again, and nothing is undoable or written to a sidecar.

use std::path::Path;
use std::time::{Duration, Instant};

use lcc_catalog::{MediaKind, Op, Photo, PhotoId, Source};
use lcc_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples};
use lcc_meta::{ColourModel, READER_VERSION, SourceColour};
use serde_json::{Value, json};

use crate::Session;

fn temp_dir(tag: &str) -> lcc_testkit::TempDir {
    lcc_testkit::TempDir::new(&format!("lc-colour-{tag}"))
}

fn jpeg() -> Vec<u8> {
    let data: Vec<u8> = (0..16 * 16 * 3).map(|i| (i % 251) as u8).collect();
    lcc_codecs::encode_jpeg(&EncodeImage::new(16, 16, 3, Samples::U8(&data)), 90, ChromaSubsampling::S444, &EncodeMeta::default()).unwrap()
}

/// A photo at `path`, imported before the source colour was read: none stored.
fn photo(id: u64, path: &Path) -> Photo {
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    Photo::new(PhotoId(id), Source::File { path: path.to_string_lossy().into_owned() }, &name, "JPEG", 16, 16, "2026-12-02T00:00:00")
}

fn add(s: &mut Session, photos: Vec<Photo>) {
    s.execute_fn("test.add", |s| {
        for p in photos {
            s.apply_system(Op::AddPhoto { photo: Box::new(p) })?;
        }
        Ok(Value::Null)
    })
    .unwrap();
}

fn colour(s: &Session, id: u64) -> Option<SourceColour> {
    s.catalog.photo(PhotoId(id)).unwrap().meta.source_colour.clone()
}

fn pump_until_idle(s: &mut Session) -> Value {
    let started = Instant::now();
    loop {
        let v = s.execute("sourceColour.pump", &json!({"pace": "normal"})).unwrap();
        if v["active"] == false {
            return v;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "the job never ended: {v}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Fills the photos with none; a file that says nothing keeps a value with empty parts, so it isn't read again; a
/// file that can't be read stays unread and is tried again; a video is not read; makes no undo step.
#[test]
fn fills_unread_photos_and_keeps_the_state_in_the_catalog() {
    let dir = temp_dir("fill");
    let good = dir.join("good.jpg");
    std::fs::write(&good, jpeg()).unwrap();
    let garbage = dir.join("garbage.jpg");
    std::fs::write(&garbage, vec![0x5a; 4096]).unwrap();
    let clip = dir.join("clip.mov");
    std::fs::write(&clip, vec![0u8; 64]).unwrap();
    let offline = dir.join("offline.jpg");
    let mut video = photo(4, &clip);
    video.kind = MediaKind::Video;
    let mut current = photo(5, &good);
    current.meta.source_colour = Some(SourceColour { bits: 16, model: ColourModel::Rgb, profile: "kept".into(), version: READER_VERSION });
    let mut s = Session::new();
    add(&mut s, vec![photo(1, &good), photo(2, &garbage), photo(3, &offline), video, current]);
    let undo = s.undo.len();
    let r = s.execute("photo.readSourceColour", &json!({"wait": true})).unwrap();
    assert_eq!(r["queued"], 4, "the photo already read by this reader is left alone: {r}");
    let last = &r["last"];
    assert_eq!((last["done"].as_u64(), last["unavailable"].as_u64()), (Some(4), Some(1)), "{r}");
    let c = colour(&s, 1).expect("read");
    assert_eq!((c.bits, c.model, c.profile.as_str(), c.version), (8, ColourModel::Rgb, "", READER_VERSION));
    assert_eq!(colour(&s, 2), Some(SourceColour::nothing_found()), "looked at, nothing found");
    assert_eq!(colour(&s, 3), None, "an unreadable file stays unread");
    assert_eq!(colour(&s, 4), Some(SourceColour::nothing_found()), "a video has no source colour");
    assert_eq!(colour(&s, 5).unwrap().profile, "kept", "a current value is never replaced");
    assert_eq!(s.undo.len(), undo, "no undo step");
    // asked again: only the offline photo is left, and it is read once its file is back
    assert_eq!(s.execute("photo.readSourceColour", &json!({"wait": true})).unwrap()["queued"], 1);
    std::fs::write(&offline, jpeg()).unwrap();
    assert_eq!(s.execute("photo.readSourceColour", &json!({"wait": true})).unwrap()["queued"], 1);
    assert_eq!(colour(&s, 3).unwrap().bits, 8);
    assert_eq!(s.execute("photo.readSourceColour", &json!({"wait": true})).unwrap()["queued"], 0, "everything is read");
    // named photos are read again whatever they hold
    assert_eq!(s.execute("photo.readSourceColour", &json!({"ids": [1, 5], "wait": true})).unwrap()["queued"], 2);
    assert_eq!(colour(&s, 5).unwrap().bits, 8, "read again, it now says what the file says");
}

/// A value an older reader left (it said nothing, or less) is read again; the photo's other metadata is untouched.
#[test]
fn a_value_from_an_older_reader_is_read_again() {
    let dir = temp_dir("older");
    let file = dir.join("a.jpg");
    std::fs::write(&file, jpeg()).unwrap();
    let mut p = photo(1, &file);
    p.meta.title = "kept".into();
    p.meta.source_colour = Some(SourceColour { version: 0, ..Default::default() });
    let mut s = Session::new();
    add(&mut s, vec![p]);
    assert_eq!(s.execute("photo.readSourceColour", &json!({"wait": true})).unwrap()["queued"], 1);
    let c = colour(&s, 1).unwrap();
    assert_eq!((c.bits, c.version), (8, READER_VERSION));
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().meta.title, "kept");
}

/// Once per library opening the pump starts the read by itself, and it ends by itself.
#[test]
fn the_pump_starts_the_read_by_itself_once() {
    let dir = temp_dir("auto");
    let file = dir.join("a.jpg");
    std::fs::write(&file, jpeg()).unwrap();
    let mut s = Session::new();
    add(&mut s, vec![photo(1, &file)]);
    let first = s.execute("sourceColour.pump", &json!({"pace": "normal"})).unwrap();
    assert_eq!(first["active"], true, "{first}");
    let done = pump_until_idle(&mut s);
    assert_eq!(done["last"]["done"], 1, "{done}");
    assert_eq!(colour(&s, 1).unwrap().bits, 8);
    // nothing new is started by later pumps
    assert_eq!(s.execute("sourceColour.pump", &json!({})).unwrap()["active"], false);
}

/// Issue #2236: a photo whose file is away (a drive that isn't connected) is not read again at every launch: the next
/// launch starts no read for it (no "Reading source colours" row for the same photos), and it is read at the launch
/// after its file is back.
#[test]
fn a_file_that_is_away_is_not_read_again_at_every_launch() {
    let dir = temp_dir("away");
    let lib = dir.join("lib");
    let good = dir.join("good.jpg");
    std::fs::write(&good, jpeg()).unwrap();
    let away = dir.join("drive").join("away.jpg");
    let launch = || {
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        s
    };
    {
        let mut s = launch();
        add(&mut s, vec![photo(1, &good), photo(2, &away)]);
        let done = pump_until_idle(&mut s);
        assert_eq!((done["last"]["done"].as_u64(), done["last"]["unavailable"].as_u64()), (Some(2), Some(1)), "{done}");
        s.close_library().unwrap();
    }
    {
        let mut s = launch();
        for _ in 0..50 {
            let v = s.execute("sourceColour.pump", &json!({"pace": "normal"})).unwrap();
            assert_eq!(v["active"], false, "nothing is read for the photo whose file is still away: {v}");
            assert_eq!(v["last"], Value::Null, "{v}");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(s.skip_record().ready(), "the record was read back, and still nothing was read");
        // asked for by name (or all of them), it is tried all the same
        assert_eq!(s.execute("photo.readSourceColour", &json!({"wait": true})).unwrap()["queued"], 1);
        s.close_library().unwrap();
    }
    std::fs::create_dir_all(dir.join("drive")).unwrap();
    std::fs::write(&away, jpeg()).unwrap();
    {
        let mut s = launch();
        let done = pump_until_idle(&mut s);
        let started = Instant::now();
        let mut done = done;
        while done["last"].is_null() && started.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(5));
            done = pump_until_idle(&mut s);
        }
        assert_eq!((done["last"]["done"].as_u64(), done["last"]["unavailable"].as_u64()), (Some(1), Some(0)), "{done}");
        assert_eq!(colour(&s, 2).unwrap().bits, 8, "read once its file is back");
    }
}

/// The stored value survives the catalog's own save and load (it is part of the photo, not a side file).
#[test]
fn the_value_is_part_of_the_catalog() {
    let mut c = lcc_catalog::Catalog::new();
    let mut p = photo(1, Path::new("/p/a.jpg"));
    p.meta.source_colour = Some(SourceColour { bits: 14, model: ColourModel::Raw, profile: String::new(), version: READER_VERSION });
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let again = lcc_catalog::Catalog::from_snapshot(&c.to_snapshot()).unwrap();
    assert_eq!(again.photo(PhotoId(1)).unwrap().meta.source_colour.as_ref().map(|c| (c.bits, c.model)), Some((14, ColourModel::Raw)));
}

/// A catalog written before the field existed (format 24) has no `source_colour` in its metadata: it reads as unread,
/// and an unread value is not written out again.
#[test]
fn metadata_from_an_older_catalog_reads_as_unread() {
    let meta: lcc_catalog::Meta = serde_json::from_value(json!({"title": "old"})).unwrap();
    assert_eq!(meta.source_colour, None);
    assert!(serde_json::to_value(&meta).unwrap().get("source_colour").is_none());
}
