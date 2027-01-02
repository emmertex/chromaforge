//! A Lightroom catalog as the source of a run ([`crate::lightroom_stream`]).
//!
//! The main test imports the same catalog, into the same library, with both importers: the one that does it in one step
//! (`lightroom_catalog::apply_prepared`, as it is when originals are read later) and the run. What they may differ in is
//! written down in [`same_photo`] and, for albums, in [`parity_of`], and nothing else.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use lcc_catalog::imports::{ExceptionKind, PhotoRow};
use lcc_catalog::record::updated;
use lcc_catalog::{Photo, Source};
use serde_json::json;

use super::*;
use crate::lightroom_catalog::{
    ApplyPrepared, CatalogImport, CatalogPhoto, CatalogRights, ImportIndex, Original, Row, SkipReason, SkippedImage, apply_prepared, never_touched,
    touch_time,
};
use crate::lightroom_labels::CollectionLabel;
use crate::lightroom_map::settable_capture_time;
use crate::lightroom_stream::LightroomStream;

mod albums;
mod kept;
mod label_names;
mod labels;

const SOURCE: &str = "/lr/cat.lrcat";
const NOW: &str = "2026-12-23T10:00:00";

// ---- random catalogs, libraries and edits

struct Rng(u64);

impl Rng {
    fn seeded(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() >> 11) as usize % n
    }
    fn one<'a, T>(&mut self, of: &'a [T]) -> &'a T {
        &of[self.below(of.len())]
    }
    fn yes(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

fn row(v: Value) -> Row {
    serde_json::from_value(v).unwrap()
}

const SETTINGS: &[&str] = &[
    "",
    "",
    "s = { Exposure2012 = 1.25, Contrast2012 = 17, CameraProfile = \"Example\" }",
    "s = { ConvertToGrayscale = true }",
    "not lua {",
    "s = { WhiteBalance = \"Custom\", Temperature = 5200, Tint = 8 }",
    "s = { CropLeft = 0.1, CropTop = 0.2, CropRight = 0.8, CropBottom = 0.9, CropAngle = 3 }",
    "s = { LensProfileEnable = 1, Exposure2012 = 0.5 }",
    "s = { LensProfileEnable = 0 }",
    "s = { Clarity2012 = -999999, UprightPreview = true }",
    "s = { }",
];
const DATES: &[&str] = &["", "", "2024-01-16T12:34:56", "2026-02-30T10:00:00", "1983", "1983-04", "nonsense", "2020-05-05T01:02:03.50"];

fn packet_of(attrs: &str) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:tiff="http://ns.adobe.com/tiff/1.0/" xmlns:aux="http://ns.adobe.com/exif/1.0/aux/" xmlns:exif="http://ns.adobe.com/exif/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmlns:xmp="http://ns.adobe.com/xap/1.0/" {attrs}/></rdf:RDF></x:xmpmeta>"#
    )
}

fn packet(r: &mut Rng) -> String {
    packet_of(r.one(&[
        "xmp:Rating=\"3\" xmp:Label=\"Red\"",
        "crs:Exposure2012=\"0.7\" crs:HasSettings=\"True\"",
        "crs:Shadows=\"-999999\"",
        "exif:DateTimeOriginal=\"2019-01-02T03:04:05\"",
        "xmp:CreateDate=\"bad\"",
        "tiff:Make=\"NIKON CORPORATION\" tiff:Model=\"NIKON Z 9\" aux:Lens=\"400.0 mm f/2.8\" exif:ExposureTime=\"1/250\" exif:FNumber=\"28/10\"",
        "tiff:Make=\"Panasonic\" tiff:Model=\"DC-LX100\" aux:Lens=\"0.0 mm f/0.0\" exif:FocalLength=\"NaN\"",
        "exif:GPSLatitude=\"51,30.5N\" exif:GPSLongitude=\"0,7.5W\"",
        "crs:CropLeft=\"0.1\" crs:CropRight=\"0.9\" crs:HasCrop=\"True\"",
    ]))
}

fn steps(r: &mut Rng, base: i64) -> Vec<Row> {
    let n = if r.yes(1) { 450 } else { *r.one(&[0usize, 0, 1, 3, 5]) };
    (0..n as i64).map(|i| row(json!({"id_local": base + i, "name": format!("S{i}"), "dateCreated": i as f64, "text": r.one(SETTINGS)}))).collect()
}

fn image(r: &mut Rng, id: i64, master: i64) -> CatalogPhoto {
    // (facts about the file are the same in every round, and for a copy: what an import in one step repairs of them in a photo
    // that is there, the run leaves)
    let file = if master == 0 { id } else { master } as usize;
    let format = ["ARW", "RAW", "JPG", "VIDEO", "DNG", ""][file % 6];
    let mut image = json!({"id_local": id, "masterImage": master, "rating": *r.one(&[0, 3, 5, 9, -1]), "pick": *r.one(&[0, 1, -1]),
        "fileFormat": format, "fileWidth": *r.one(&[20, 0, 30]), "fileHeight": *r.one(&[10, 0, 40]),
        "orientation": r.one(&["AB", "BC", "DA", "BA", "??"]), "captureTime": r.one(DATES), "colorLabels": r.one(&["", "Red", "Grün", "green"]),
        "copyName": r.one(&["", "", "Mono"])});
    let o = image.as_object_mut().unwrap();
    match r.below(5) {
        0 => {
            o.insert("touchTime".into(), json!(0));
            o.insert("touchCount".into(), json!(0));
        }
        1 => {}
        2 => {
            o.insert("touchTime".into(), json!("text"));
        }
        _ => {
            o.insert("touchTime".into(), json!(814_504_925.0 + r.below(9) as f64));
        }
    }
    if file.is_multiple_of(2) {
        o.insert("exifCameraModel".into(), json!(["NIKON Z 9", "NIKON Z 8", "NIKON Z 6_2", "DC-LX100"][file / 2 % 4]));
    }
    if !file.is_multiple_of(4) {
        o.insert("exifCameraSerial".into(), json!(format!("200012{file}")));
    }
    if file.is_multiple_of(3) {
        o.insert("cameraMake".into(), json!("SONY"));
        o.insert("cameraModel".into(), json!(["ILCE-9", "DC-LX100"][file / 3 % 2]));
        o.insert("lens".into(), json!("FE 50mm"));
    }
    let kind = ["ARW", "NEF", "NEF", "JPG", "mp4"][file % 5];
    let kind = if r.yes(6) { "txt" } else { kind };
    CatalogPhoto {
        source_id: id,
        uuid: if id % 5 != 0 { format!("u{id}") } else { String::new() },
        path: format!("/missing/SA9000{}.{kind}", if r.yes(90) { id } else { 1 }),
        image: row(image),
        settings: r.one(SETTINGS).to_string(),
        xmp: match r.below(6) {
            0 => "<broken".into(),
            1 | 2 => packet(r),
            3 => lcc_meta::write_xmp(&lcc_meta::Metadata::default(), Some(r#"{"light": "bright", "effects": {"clarity": 40}}"#)),
            _ => String::new(),
        },
        keywords: if r.yes(40) { vec!["Travel|Goa".into(), "x".into()] } else { vec![] },
        history: steps(r, 100),
        snapshots: {
            let mut v = steps(r, 500);
            v.truncate(4);
            v
        },
        caption: if r.yes(30) { "Cap".into() } else { String::new() },
        rights: CatalogRights {
            copyright: if r.yes(30) { "(c)".into() } else { String::new() },
            creator: if r.yes(30) { "Me".into() } else { String::new() },
        },
        original: match r.below(12) {
            0 => Original::Refused("no".into()),
            1 => Original::NotHere,
            _ => Original::Local,
        },
        as_shot_white: r.yes(30).then_some((5000.0, 4.0)),
        capture_one: None,
    }
}

fn catalog_of(photos: Vec<CatalogPhoto>) -> CatalogImport {
    CatalogImport {
        kind: Default::default(),
        develop_read: false,
        source: SOURCE.into(),
        photos,
        collections: vec![],
        members: vec![],
        collection_content: vec![],
        stacks: vec![],
        warnings: vec![],
        skipped: vec![],
        folder_labels: vec![],
        collection_labels: vec![],
        not_media: vec![],
    }
}

/// A catalog of up to nine images: an image is a copy of the same master, or a master, in every round.
fn random_catalog(r: &mut Rng) -> CatalogImport {
    let n = 1 + r.below(9) as i64;
    let master_of = |id: i64| if id >= 6 { id - 5 } else { 0 };
    let photos: Vec<CatalogPhoto> = (1..=n)
        .map(|id| {
            let master = master_of(id);
            image(r, id, master)
        })
        .collect();
    let mut data = catalog_of(photos);
    // (a copy has its master's path and capture time)
    let masters: HashMap<i64, (String, Value)> =
        data.photos.iter().map(|p| (p.source_id, (p.path.clone(), p.image["captureTime"].clone()))).collect();
    for p in &mut data.photos {
        if let Some((path, time)) = masters.get(&master_of(p.source_id)) {
            p.path = path.clone();
            p.image.insert("captureTime".into(), time.clone());
        }
    }
    random_collections(r, &mut data);
    if r.yes(10) {
        data.skipped = vec![SkippedImage { image: 900, reason: SkipReason::MissingFolder }];
    }
    data
}

const RULES: &[&str] = &[
    "s = { { criteria = \"rating\", operation = \">=\", value = 3 }, combine = \"intersect\" }",
    "s = { { criteria = \"collection\", operation = \"any\", value = \"trip best\" }, combine = \"intersect\" }",
    "s = { { criteria = \"collection\", operation = \"beginsWith\", value = \"b\" }, combine = \"union\" }",
    "s = { { criteria = \"collection\", operation = \"==\", value = \"nowhere\" }, combine = \"union\" }",
    "s = { { criteria = \"noSuchRule\", operation = \"==\", value = 1 }, combine = \"union\" }",
    "s = {",
];

/// A saved print: a package that names the images 1, 3, 7 and 99, a grid, and layouts that can't be used.
pub(super) const PRINTS: &[&str] = &[
    r#"s = { _engineIdentifier = "com.adobe.lightroom.print.engine.package.custom", _pageDimensions_x = 612, _pageDimensions_y = 792,
        _engineSettings = { ["com.adobe.lightroom.print.engine.package.custom"] = { numLayoutPages = 1, pages = { { cells = {
            { bounds = AgMutableRect( 0, 0, 200, 200 ), imageID = 1, page = 1 }, { bounds = AgMutableRect( 200, 0, 400, 200 ), imageID = 3, page = 1 },
            { bounds = AgMutableRect( 0, 200, 200, 400 ), imageID = 7, page = 1 }, { bounds = AgMutableRect( 200, 200, 400, 400 ), imageID = 99, page = 1 },
        } } } } } }"#,
    r#"s = { _engineIdentifier = "com.adobe.lightroom.print.engine.grid", _pageDimensions_x = 612, _pageDimensions_y = 792,
        _engineSettings = { ["com.adobe.lightroom.print.engine.grid"] = { template_cells_h = 2, template_cells_v = 2 } } }"#,
    "s = { _engineIdentifier = \"no such engine\" }",
    "s = {",
];

/// Up to ten collections, each of a kind of its own in every round, in sets and in what is no set, and some stacks.
fn random_collections(r: &mut Rng, data: &mut CatalogImport) {
    let kind_of = |id: i64| match id {
        1 | 2 | 6 => "com.adobe.ag.library.group",
        3 | 4 => "com.adobe.ag.library.collection",
        5 | 8 => "com.adobe.ag.library.smart_collection",
        7 | 10 => "com.adobe.ag.print",
        _ => "com.adobe.ag.book",
    };
    // (the labels have draws of their own, so that the rest of a seed's catalog is what it was without them)
    let mut l = Rng::seeded(r.0);
    let names = ["Trip", "Best", "best of", "Other", "Ünïcode", ""];
    for id in 1..=10i64 {
        if r.yes(30) {
            continue;
        }
        let parent = if r.yes(45) { 0 } else { *r.one(&[id - 1, 1, 2, 99]) };
        let parent = if parent < id || parent == 99 { parent } else { 0 };
        let mut c = json!({"id_local": id, "name": r.one(&names), "creationId": kind_of(id), "parent": parent});
        if r.yes(6) {
            c["systemOnly"] = json!(1);
        }
        data.collections.push(row(c.clone()));
        if r.yes(8) {
            // (the same row twice, or another collection with its id)
            if r.yes(70) {
                c["name"] = json!("Bis");
            }
            data.collections.push(row(c));
        }
        if l.yes(40) {
            data.collection_labels.push(CollectionLabel { collection: id, label: *l.one(&lcc_catalog::ColorLabel::ALL) });
        }
        let content = match kind_of(id) {
            "com.adobe.ag.library.smart_collection" => Some(("ag.library.smart_collection", *r.one(RULES))),
            "com.adobe.ag.print" => Some(("com.adobe.ag.print", *r.one(PRINTS))),
            _ => None,
        };
        if let Some((module, content)) = content.filter(|_| r.yes(90)) {
            data.collection_content.push(row(json!({"collection": id, "owningModule": module, "content": content})));
        }
        if !kind_of(id).ends_with("group") {
            for _ in 0..r.below(6) {
                data.members.push(row(json!({"collection": id, "image": 1 + r.below(10), "positionInCollection": r.one(&["a", "b", "c", "~", ""])})));
            }
        }
    }
    for at in (1..data.collections.len()).rev() {
        let other = r.below(at + 1);
        data.collections.swap(at, other);
    }
    if r.yes(10) {
        data.members.push(row(json!({"collection": null, "image": 1})));
    }
    for _ in 0..r.below(9) {
        let stack = if r.yes(5) { json!(null) } else { json!(1 + r.below(3)) };
        let row_of = json!({"stack": stack, "image": 1 + r.below(10), "position": *r.one(&[1, 2, 3]), "collapsed": r.below(2)});
        data.stacks.push(row(row_of));
    }
}

/// What a user does to some of the albums and stacks.
fn random_album_edits(r: &mut Rng, s: &mut Session) {
    let albums: Vec<lcc_catalog::Album> = s.catalog.albums().cloned().collect();
    let photos: Vec<PhotoId> = s.catalog.photos().map(|p| p.id).collect();
    let mut l = Rng::seeded(r.0);
    for a in albums {
        let parent = s.catalog.albums().any(|b| b.parent == Some(a.id));
        let id = a.id;
        let mut ops = Vec::new();
        if l.yes(25) {
            let label = if l.yes(60) { Some(*l.one(&lcc_catalog::ColorLabel::ALL)) } else { None };
            ops.push(Op::SetAlbumLabel { id, label });
        }
        match r.below(14) {
            0 => ops.push(Op::RenameAlbum { id, name: "Mine".into() }),
            1 if !parent => ops.push(Op::RemoveAlbum { id }),
            2 => ops.push(Op::MoveAlbum { id, parent: None }),
            3 if !a.folder && !a.is_smart() => {
                let mut photos: Vec<PhotoId> = a.photos.iter().copied().skip(1).collect();
                photos.reverse();
                ops.push(Op::SetAlbumPhotos { id, photos });
            }
            4 if !a.folder && !a.is_smart() => ops.push(Op::SetAlbumCreation { id, creation: None }),
            // (one of another kind with its id: a folder, a smart album, a plain one)
            n @ 5..=7 if !parent => {
                let mut b = lcc_catalog::Album::new(id, a.name.clone());
                b.folder = n == 5;
                b.smart = (n == 6).then(Default::default);
                ops.extend([Op::RemoveAlbum { id }, Op::AddAlbum { album: b }]);
            }
            _ => {}
        }
        if !ops.is_empty() {
            s.commit("Edit", Op::Batch { ops }).unwrap();
        }
    }
    for id in s.catalog.stacks().map(|k| k.id).collect::<Vec<_>>() {
        if r.yes(30) {
            s.commit("Edit", Op::RemoveStack { id }).unwrap();
        }
    }
    let free: Vec<PhotoId> = photos.iter().copied().filter(|p| s.catalog.photo(*p).is_some() && s.catalog.stack_of(*p).is_none()).collect();
    if r.yes(20) && free.len() > 1 {
        let id = s.catalog.alloc_stack_id();
        s.commit("Edit", Op::AddStack { stack: lcc_catalog::Stack { id, photos: free[..2].to_vec(), collapsed: true } }).unwrap();
    }
}

/// What a user does to some of the photos.
fn random_edits(r: &mut Rng, s: &mut Session) {
    let ids: Vec<PhotoId> = s.catalog.photos().map(|p| p.id).collect();
    for id in ids {
        let mut p = (**s.catalog.photo(id).unwrap()).clone();
        if r.yes(30) {
            p.rating = 4;
            p.label = Some(lcc_catalog::ColorLabel::Blue);
            p.meta.caption = "mine".into();
            p.meta.keywords = vec!["mine".into()];
        }
        if r.yes(30) {
            p.develop = Arc::new(lcc_develop::apply_partial(&p.develop, &json!({"light": {"exposure": 2.0}}), 1.0));
            p.edited = Some("2026-01-01T00:00:00".into());
        }
        if r.yes(20) {
            p.develop = Arc::new(p.camera_defaults());
            p.history.clear();
            p.history_cursor = None;
            p.edited = None;
            p.import_look = None;
        }
        if r.yes(15) {
            p.local = true;
            p.local_baseline = r.yes(50).then(|| {
                let mut q = p.clone();
                q.local_baseline = None;
                q.fingerprint()
            });
        }
        if r.yes(15) {
            p.captured = Some("not a date".into());
        }
        if r.yes(10) {
            p.deleted = true;
        }
        if r.yes(10) {
            p.meta.gps = None;
            p.meta.gps_removed = Some((1.0, 2.0));
        }
        if r.yes(20) && p.history.len() > 1 {
            p.history_cursor = Some(0);
        }
        if r.yes(20) {
            p.as_shot_wb = Some((5100.0, 2.0));
            p.width = 60;
            p.height = 40;
        }
        if r.yes(8) {
            p.source = Source::File { path: format!("/moved/{}", p.file_name) };
        }
        let gone = r.yes(5) && s.catalog.photos().all(|q| q.copy_of != Some(id));
        let mut ops = vec![Op::RemovePhoto { id }];
        if !gone {
            ops.push(Op::AddPhoto { photo: Box::new(p) });
        }
        s.commit("Edit", Op::Batch { ops }).unwrap();
    }
    random_album_edits(r, s);
    s.persist().unwrap();
}

fn on_disk(tag: &str) -> (lcc_testkit::TempDir, Session) {
    // (tests side by side in one process make the same library)
    static MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = lcc_testkit::TempDir::new(&format!("ir-lr-{tag}-{}", MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let mut s = Session::new().with_fs();
    s.open_library(&dir, false).expect("a library opens");
    s.clock = Box::new(|| NOW.into());
    (dir, s)
}

fn random_defaults(r: &mut Rng, s: &mut Session) {
    if r.yes(30) {
        s.import_defaults.copyright = "Default (c)".into();
        s.import_defaults.creator = "Default".into();
    }
    s.import_defaults.crop_unconstrained = r.yes(30);
    if r.yes(40) {
        let n = r.below(20);
        let id = s.presets.get(n).map(|p| p.id.clone());
        s.import_defaults.raw_preset = id.clone();
        s.import_defaults.other_preset = id;
    }
    if r.yes(30) {
        s.body_profiles.insert("ILCE-9|file:SA".into(), "lc".into());
    }
}

/// A session without a folder that holds the same records and defaults.
fn twin(s: &Session) -> Session {
    let mut t = Session::new();
    t.clock = Box::new(|| NOW.into());
    t.catalog = s.catalog.clone();
    t.import_defaults = s.import_defaults.clone();
    t.metadata_presets = s.metadata_presets.clone();
    t.presets = s.presets.clone();
    t.body_profiles = s.body_profiles.clone();
    t
}

// ---- the two importers

/// What the import says of the catalog, but for what it says of an image.
fn in_one_step(s: &mut Session, data: &CatalogImport, update_existing: bool, index: &mut ImportIndex) -> Vec<String> {
    let undo0 = s.undo.len();
    let context = ApplyPrepared { update_existing, files: Default::default(), index, archive_path: None, missing_sources: &HashSet::new(), undo0 };
    let report = apply_prepared(s, data.clone(), context).unwrap().report;
    let said = report["warnings"].as_array().unwrap().iter().map(|w| w.as_str().unwrap().to_string());
    said.filter(|w| !w.starts_with("image ") && !w.contains("edit time")).collect()
}

fn streamed(s: &mut Session, data: &CatalogImport, update_existing: bool, index: &ImportIndex, rows: usize) -> Ended {
    let mut run = s.begin_import(begin_source(update_existing), RunOptions::default()).expect("an import begins");
    run.set_chunk_rows(rows);
    let mut source = LightroomStream::new(s, data.clone(), index.clone()).expect("a sound catalog");
    finish(s, &mut run, &mut source)
}

/// The rows of import `id`.
fn rows_of(s: &Session, id: ImportId) -> Vec<PhotoRow> {
    s.catalog.import(id).unwrap().chunks.values().flat_map(|c| c.photos.iter().cloned()).collect()
}

/// The fields in which two records differ, by path (a photo is a page of text: what is not the same is a line).
fn differences(a: &Value, b: &Value, at: &str, out: &mut Vec<String>) {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for k in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                differences(x.get(k).unwrap_or(&Value::Null), y.get(k).unwrap_or(&Value::Null), &format!("{at}.{k}"), out);
            }
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
            for (i, (x, y)) in x.iter().zip(y).enumerate() {
                differences(x, y, &format!("{at}[{i}]"), out);
            }
        }
        _ if a == b => {}
        (Value::Array(x), Value::Array(y)) => out.push(format!("{at}: {} entries, {} entries", x.len(), y.len())),
        _ => out.push(format!("{at}: {a}, {b}")),
    }
}

fn assert_same<T: PartialEq + serde::Serialize>(what: &str, run: &T, step: &T) {
    if run != step {
        let mut out = Vec::new();
        differences(&json!(run), &json!(step), "", &mut out);
        out.truncate(20);
        panic!("{what}: the run's, the other's\n{}", out.join("\n"));
    }
}

/// `run`: a photo that was in the library as `was`, after the run; `step`: the same photo after the import in one step.
/// They differ in two things: facts about the file (what kind it is, its camera), which the run never writes, and an edit date
/// that the source can't give (`untimed`), where the run leaves the one the photo has.
fn same_photo(what: &str, was: &Photo, run: &Photo, step: &Photo, untimed: bool, images: usize) {
    let mut step = updated(step, was).unwrap();
    if untimed && (was.edited.is_some() || images > 1) && run.edited != step.edited {
        // (of two images on one photo the first may have given it a date that the second then leaves)
        assert!(run.edited == was.edited || images > 1, "{what}");
        step.edited = run.edited.clone();
    }
    assert_same(what, run, &step);
}

/// The kinds of lines that are of an image.
const OF_IMAGES: &[&str] = &["pathRefused", "notMedia", "recordIncomplete", "masterSkipped"];

/// What the catalogs of the seeds held.
type Seen = BTreeMap<&'static str, usize>;

fn parity(seeds: std::ops::RangeInclusive<u64>) {
    // (several at a time, and every seed that fails is named)
    let next = std::sync::atomic::AtomicU64::new(*seeds.start());
    let work = || {
        let (mut seen, mut failed) = (Seen::new(), Vec::new());
        loop {
            let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if seed > *seeds.end() {
                return (seen, failed);
            }
            match std::panic::catch_unwind(|| parity_of(seed)) {
                Ok(s) => s.into_iter().for_each(|(what, n)| *seen.entry(what).or_default() += n),
                Err(_) => failed.push(seed),
            }
        }
    };
    let mut seen = Seen::new();
    let mut failed: Vec<u64> = Vec::new();
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..6).map(|_| scope.spawn(work)).collect();
        for w in workers {
            let (s, f) = w.join().unwrap();
            s.into_iter().for_each(|(what, n)| *seen.entry(what).or_default() += n);
            failed.extend(f);
        }
    });
    failed.sort_unstable();
    assert!(failed.is_empty(), "seeds {failed:?} (each has said why)");
    println!("{seen:#?}");
    // (the catalogs hold every case)
    let cases = [
        "changed",
        "new",
        "new copies",
        "two images",
        "again, updating",
        "again, not updating",
        "albums that gained photos",
        "smart albums",
        "smart albums that test albums",
        "albums in a set",
        "saved prints",
        "albums with a label",
        "albums that took a label",
        "layouts not added",
        "stacks",
        "lines",
    ];
    for what in cases {
        assert!(seen.get(what).is_some_and(|n| *n > 0), "{what}: {seen:?}");
    }
}

fn parity_of(seed: u64) -> Seen {
    let mut seen = Seen::new();
    let mut count = |what, n: usize| *seen.entry(what).or_default() += n;
    let mut r = Rng::seeded(seed);
    let (_dir, mut s) = on_disk("parity");
    random_defaults(&mut r, &mut s);
    // (what an import in one step knows of the earlier ones; and what is left of it when the runs began)
    let (mut index, mut legacy) = (ImportIndex::default(), ImportIndex::default());
    for round in 0..4 {
        let what = format!("seed {seed} round {round}");
        let data = random_catalog(&mut r);
        let update_existing = r.yes(50);
        if round == 0 && r.yes(40) {
            // a library that an import in one step made
            in_one_step(&mut s, &data, update_existing, &mut legacy);
            index = legacy.clone();
            s.persist().unwrap();
            random_edits(&mut r, &mut s);
            continue;
        }
        let was = s.catalog.clone();
        let mut t = twin(&s);
        let mut said = in_one_step(&mut t, &data, update_existing, &mut index);
        let rows = *r.one(&[1usize, 2, 3, 100]);
        let ended = streamed(&mut s, &data, update_existing, &legacy, rows);
        assert_eq!(ended.end, End::Complete, "{what}: {ended:?}");
        let ids = |c: &Catalog| c.photos().map(|p| p.id).collect::<Vec<_>>();
        assert_eq!(ids(&s.catalog), ids(&t.catalog), "{what}");
        // (which image a photo stands for: from the index of the import in one step)
        let mut images: HashMap<PhotoId, Vec<&CatalogPhoto>> = HashMap::new();
        for p in &data.photos {
            if let Some(id) = index.photos.get(&crate::lightroom_catalog::identity(&data, p)) {
                images.entry(PhotoId(*id)).or_default().push(p);
            }
        }
        let untimed = |id: PhotoId| images.get(&id).is_some_and(|i| i.iter().any(|i| touch_time(&i.image).is_none() && !never_touched(&i.image)));
        for p in s.catalog.photos() {
            let q = t.catalog.photo(p.id).unwrap();
            let what = format!("{what}, photo {:?} {}", p.id, p.file_name);
            match was.photo(p.id) {
                Some(was) => {
                    same_photo(&what, was, p, q, untimed(p.id), images.get(&p.id).map_or(0, Vec::len));
                    count("there before", 1);
                    count("changed", usize::from(was != p));
                    count("two images", usize::from(images.get(&p.id).is_some_and(|i| i.len() > 1)));
                }
                // (the original is two images' photo: the run makes the copy from what both left, the other from its own image's part)
                None if p.copy_of.is_some_and(|m| images.get(&m).is_some_and(|i| i.len() > 1)) => count("copies of two images", 1),
                None => {
                    let mut q = (**q).clone();
                    // (a copy with no edit time of its own has its master's, and the master may have kept one)
                    if let Some(master) = p.copy_of.filter(|m| was.photo(*m).is_some())
                        && untimed(master)
                        && p.edited != q.edited
                    {
                        assert_eq!(p.edited, s.catalog.photo(master).unwrap().edited, "{what}");
                        q.edited = p.edited.clone();
                    }
                    // (nor a capture time of its original's, where the library's is no date and stayed)
                    if p.copy_of.and_then(|m| was.photo(m)).is_some_and(|m| !settable_capture_time(m.captured.as_deref())) {
                        assert!(settable_capture_time(p.captured.as_deref()), "{what}");
                        q.captured = p.captured.clone();
                    }
                    assert_same(&what, &**p, &q);
                    count("new", 1);
                    count("new copies", usize::from(p.copy_of.is_some()));
                }
            }
        }
        // the same is said of the collections and stacks (of those that were there the run says less)
        if was.albums().next().is_none() && was.stacks().next().is_none() {
            let of_images = |l: &Value| l["reason"].as_str().is_none_or(|r| r.starts_with("image "));
            let mut lines: Vec<String> = lines(&s, ended.import)
                .iter()
                .filter(|l| l["type"] == "exception" && !of_images(l) && !OF_IMAGES.contains(&l["kind"].as_str().unwrap()))
                .map(|l| l["reason"].as_str().unwrap().to_string())
                .collect();
            let catalog = LightroomStream::new(&s, data.clone(), ImportIndex::default()).unwrap().warnings();
            lines.extend(catalog.into_iter().filter(|w| !w.starts_with("image ")));
            lines.sort();
            said.sort();
            assert_eq!(lines, said, "{what}");
            count("lines", lines.len());
        }
        // the albums: only an album that was there doesn't get the layout of a saved print
        let albums = |c: &Catalog| c.albums().map(|a| a.id).collect::<Vec<_>>();
        assert_eq!(albums(&s.catalog), albums(&t.catalog), "{what}");
        for a in s.catalog.albums() {
            let mut b = t.catalog.album(a.id).unwrap().clone();
            match was.album(a.id) {
                Some(was) => {
                    if was.creation.is_none() && b.creation.is_some() {
                        b.creation = None;
                        count("layouts not added", 1);
                    }
                    count("albums there before", 1);
                    count("albums that gained photos", usize::from(a.photos.len() > was.photos.len()));
                    count("albums that took a label", usize::from(a.label != was.label));
                }
                None => {
                    count("albums", 1);
                    count("smart albums", usize::from(a.is_smart()));
                    count("smart albums that test albums", usize::from(a.smart.as_ref().is_some_and(|f| !f.albums_tested().is_empty())));
                    count("albums in a set", usize::from(a.parent.is_some()));
                    count("saved prints", usize::from(a.creation.is_some()));
                    count("albums with a label", usize::from(a.label.is_some()));
                }
            }
            assert_same(&format!("{what}, album {:?} {}", a.id, a.name), a, &b);
        }
        let stacks = |c: &Catalog| c.stacks().cloned().collect::<Vec<_>>();
        assert_eq!(stacks(&s.catalog), stacks(&t.catalog), "{what}");
        count("stacks", s.catalog.stacks().filter(|k| was.stack(k.id).is_none()).count());
        // again: nothing changes, and only the images that are left out get a row
        let old = s.catalog.clone();
        let again = streamed(&mut s, &data, update_existing, &legacy, rows);
        assert_eq!(again.end, End::Complete, "{what}, again: {again:?}");
        if images.values().any(|i| i.len() > 1) {
            // (two images on one photo: each finds what the other left)
            count("not compared again", 1);
        } else {
            for p in old.photos() {
                assert_same(&format!("{what}, again, photo {:?}", p.id), s.catalog.photo(p.id).unwrap(), p);
            }
            assert_eq!(s.catalog.len(), old.len(), "{what}, again");
            let wrote: Vec<PhotoRow> = rows_of(&s, again.import).into_iter().filter(|r| !r.skipped).collect();
            assert!(wrote.is_empty(), "{what}, again: {wrote:?}");
            count(if update_existing { "again, updating" } else { "again, not updating" }, data.photos.len());
        }
        assert_eq!(dump(&s.catalog).albums, dump(&old).albums, "{what}, again");
        assert_eq!(dump(&s.catalog).stacks, dump(&old).stacks, "{what}, again");
        let wrote = s.catalog.import(again.import).unwrap().chunks.values().map(|c| c.albums.len() + c.stacks.len()).sum::<usize>();
        assert_eq!(wrote, 0, "{what}, again");
        random_edits(&mut r, &mut s);
    }
    seen
}

#[test]
fn a_catalog_imported_by_a_run_and_in_one_step_gives_the_same_library() {
    parity(1..=12);
}

#[test]
#[ignore = "takes minutes: many more random catalogs"]
fn many_catalogs_imported_by_a_run_and_in_one_step_give_the_same_library() {
    parity(13..=600);
}

// ---- small catalogs, by hand

/// Image `id`, a master (`master` 0) or a copy, with settings, an edit time and nothing that a report would name.
fn plain(id: i64, master: i64, rating: i64) -> CatalogPhoto {
    CatalogPhoto {
        source_id: id,
        uuid: format!("u{id}"),
        path: format!("/lr/{:04}.jpg", if master == 0 { id } else { master }),
        image: row(json!({"id_local": id, "masterImage": master, "rating": rating, "fileFormat": "JPG", "fileWidth": 30, "fileHeight": 20,
            "captureTime": "2024-01-16T12:34:56", "copyName": if master == 0 { String::new() } else { format!("Copy {id}") }, "touchTime": 814_504_925.0})),
        settings: "s = { Exposure2012 = 1.25 }".into(),
        xmp: String::new(),
        keywords: vec![format!("k{id}")],
        history: vec![row(json!({"id_local": 1, "name": "Import", "dateCreated": 1.0, "text": "s = { Exposure2012 = 0.5 }"}))],
        snapshots: vec![],
        caption: String::new(),
        rights: CatalogRights::default(),
        original: Original::Local,
        as_shot_white: None,
        capture_one: None,
    }
}

fn masters(ids: impl IntoIterator<Item = i64>) -> CatalogImport {
    catalog_of(ids.into_iter().map(|id| plain(id, 0, 3)).collect())
}

/// Put a photo of the user's in the library.
fn add(s: &mut Session, path: &str) -> PhotoId {
    let id = s.catalog.alloc_photo_id();
    let name = path.rsplit('/').next().unwrap();
    let p = Photo::new(id, Source::File { path: path.into() }, name, "JPG", 30, 20, "2026-01-01T00:00:00");
    s.commit("Add", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    s.persist().unwrap();
    id
}

fn source(s: &Session, data: &CatalogImport) -> LightroomStream {
    LightroomStream::new(s, data.clone(), ImportIndex::default()).unwrap()
}

fn import(s: &mut Session, data: &CatalogImport, update_existing: bool) -> Ended {
    let ended = streamed(s, data, update_existing, &ImportIndex::default(), 100);
    assert_eq!(ended.end, End::Complete, "{ended:?}");
    ended
}

/// The rows of an import in short: the image, whether it has a photo, was added, was left out.
fn short(s: &Session, id: ImportId) -> Vec<(i64, bool, bool, bool)> {
    rows_of(s, id).iter().map(|r| (r.source_id, r.photo.is_some(), r.added, r.skipped)).collect()
}

fn at_path(s: &Session, path: &str) -> Vec<PhotoId> {
    s.catalog.photos().filter(|p| matches!(&p.source, Source::File { path: q } if q == path)).map(|p| p.id).collect()
}

/// The lines of a finished import's exceptions file.
fn lines(s: &Session, id: ImportId) -> Vec<Value> {
    let path = exceptions_path(s.catalog_dir().unwrap(), id);
    std::fs::read_to_string(path).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// A maker that does something to the library after the first units are made and before they are applied.
struct Between<F> {
    inner: LightroomStream,
    then: Option<F>,
}

impl<F: FnOnce(&mut Catalog)> UnitSource for Between<F> {
    fn units(&mut self, ask: &Ask<'_>, ids: &mut Planner<'_>) -> Supply {
        let supply = self.inner.units(ask, ids);
        if let Supply::Ready(p) = &supply
            && !p.units.is_empty()
            && let Some(then) = self.then.take()
        {
            then(ids.catalog_mut());
        }
        supply
    }
}

// ---- which photo it is, and which rows are written

#[test]
fn an_unchanged_photo_gets_a_row_only_when_something_looks_it_up_and_only_once() {
    let (_dir, mut s) = on_disk("rows");
    let mut data = masters(1..=4);
    data.photos.push(plain(5, 2, 1));
    data.collections = vec![row(json!({"id_local": 1, "name": "A", "creationId": "com.adobe.ag.library.collection"}))];
    // (1 is in a collection that isn't there, which is as good as in none)
    data.members = vec![row(json!({"collection": 1, "image": 3})), row(json!({"collection": 2, "image": 1}))];
    data.stacks = vec![row(json!({"stack": 1, "image": 4}))];
    // (the photos are in the library, exactly as the catalog has them, but no import has a row for them)
    let mut index = ImportIndex::default();
    in_one_step(&mut s, &data, false, &mut index);
    s.persist().unwrap();
    let first = import(&mut s, &data, false).import;
    // 1 is named by nothing. The copy 5 is not in the index that this run was given: it is another photo to it
    assert_eq!(short(&s, first), [(2, true, false, false), (3, true, false, false), (4, true, false, false), (5, true, true, false)]);
    let copies: Vec<PhotoId> = s.catalog.photos().filter(|p| p.copy_of.is_some()).map(|p| p.id).collect();
    assert_eq!(copies.len(), 2);
    let second = import(&mut s, &data, false).import;
    assert_eq!(short(&s, second), [], "the first import's rows say it all");
    // an image that something names from now on
    data.members.push(row(json!({"collection": 1, "image": 1})));
    let third = import(&mut s, &data, true).import;
    assert_eq!(short(&s, third), [(1, true, false, false)]);
    // and with the index of the import in one step, the copy is the one it made
    let (_dir, mut t) = on_disk("rows-index");
    in_one_step(&mut t, &data, false, &mut ImportIndex::default());
    t.persist().unwrap();
    let before = dump(&t.catalog);
    let ended = streamed(&mut t, &data, false, &index, 100);
    assert_eq!(rows_of(&t, ended.import).iter().filter(|r| r.added).count(), 0);
    assert_eq!(dump(&t.catalog), before);
}

#[test]
fn an_identity_counts_only_for_a_photo_with_the_image_s_path() {
    // two catalogs that share identities and not files: a copy of a catalog that went its own way
    let (_dir, mut s) = on_disk("path");
    import(&mut s, &masters(1..=2), true);
    let mut other = masters(1..=2);
    for p in &mut other.photos {
        p.path = p.path.replace("/lr/", "/other/");
        p.image.insert("rating".into(), json!(1));
    }
    import(&mut s, &other, true);
    assert_eq!(s.catalog.len(), 4);
    assert_eq!(s.catalog.photo(at_path(&s, "/lr/0001.jpg")[0]).unwrap().rating, 3);
    // the first catalog again: the newest row of its identities names a photo with another path, so the path finds it
    import(&mut s, &masters(1..=2), true);
    assert_eq!(s.catalog.len(), 4);
}

#[test]
fn a_copy_that_was_left_out_once_is_still_the_copy_it_was() {
    let (_dir, mut s) = on_disk("left-out-once");
    let mut data = masters(1..=1);
    data.photos.push(plain(2, 1, 1));
    import(&mut s, &data, true);
    let mut refused = data.clone();
    refused.photos[0].original = Original::Refused("it is on another computer".into());
    let ended = import(&mut s, &refused, true);
    assert_eq!(short(&s, ended.import), [(1, false, false, true), (2, false, false, true)]);
    let before = dump(&s.catalog);
    let again = import(&mut s, &data, true);
    assert_eq!(dump(&s.catalog), before, "no second copy");
    // (the master is looked up by its copy, and the newest row of it names no photo)
    assert_eq!(short(&s, again.import), [(1, true, false, false)]);
}

#[test]
fn two_images_of_one_original_are_two_photos_unless_the_library_had_it() {
    let two = |a: i64, b: i64| {
        let mut data = masters([1, 2]);
        data.photos[1].path = data.photos[0].path.clone();
        data.photos[0].image.insert("rating".into(), json!(a));
        data.photos[1].image.insert("rating".into(), json!(b));
        data
    };
    let (_dir, mut s) = on_disk("two-new");
    let ended = import(&mut s, &two(1, 2), true);
    assert_eq!((s.catalog.len(), short(&s, ended.import).len()), (2, 2));
    // (also where the first is in the library by the time the second is looked at)
    let (_dir1, mut one_by_one) = on_disk("two-new-1");
    streamed(&mut one_by_one, &two(1, 2), true, &ImportIndex::default(), 1);
    assert_eq!(one_by_one.catalog.photos().map(|p| p.rating).collect::<Vec<_>>(), [1, 2]);
    // each finds its own again
    let before = dump(&s.catalog);
    import(&mut s, &two(1, 2), true);
    assert_eq!(dump(&s.catalog), before);
    // a photo that was there is both, and the later image goes on top of the earlier: a chunk of its own
    let (_dir, mut s) = on_disk("two-there");
    let mine = add(&mut s, "/lr/0001.jpg");
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    let mut source = source(&s, &two(1, 2));
    for rating in [1, 2] {
        assert_eq!(run.step(&mut s, TurnHost::Frame, &mut source), Step::Progress(Progress::Chunk { phase: Phase::Masters, units: 1 }));
        assert_eq!(s.catalog.photo(mine).unwrap().rating, rating);
    }
    assert_eq!(finish(&mut s, &mut run, &mut source).end, End::Complete);
    assert_eq!(s.catalog.len(), 1);
}

#[test]
fn an_ask_looks_at_as_many_images_as_a_chunk_takes_and_no_more() {
    for n in [0, 1, 4, 5, 6, 10, 11] {
        let (_dir, mut s) = on_disk("limit");
        let data = masters(1..=n);
        let steps = |s: &mut Session| {
            let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
            run.set_chunk_rows(5);
            let mut source = source(s, &data);
            let mut out = Vec::new();
            loop {
                match run.step(s, TurnHost::Frame, &mut source) {
                    Step::Progress(Progress::Advanced { to: Phase::Copies }) => {}
                    Step::Progress(Progress::Advanced { .. } | Progress::Read) if out.is_empty() && n > 0 => out.push(0),
                    Step::Progress(Progress::Chunk { units, .. }) => out.push(units),
                    Step::Progress(_) => {}
                    Step::Ended(e) => {
                        assert_eq!(e.end, End::Complete);
                        return out;
                    }
                    other => panic!("{other:?}"),
                }
            }
        };
        let chunks = steps(&mut s);
        let want: Vec<usize> = (0..n as usize).step_by(5).map(|at| (n as usize - at).min(5)).collect();
        assert_eq!(chunks.iter().copied().filter(|c| *c > 0).collect::<Vec<_>>(), want, "{n}");
        assert_eq!(s.catalog.len(), n as usize);
        // again: no row
        assert_eq!(steps(&mut s).iter().sum::<usize>(), 0, "{n}");
    }
}

#[test]
fn an_ask_ends_early_where_the_images_have_many_history_steps() {
    // (the bound is 20,000 steps and snapshots together)
    for (steps, chunks) in [(vec![9_999, 10_000, 1], vec![3]), (vec![10_000, 10_000, 1], vec![2, 1]), (vec![20_001, 20_001], vec![1, 1])] {
        let (_dir, mut s) = on_disk("steps");
        let mut data = masters(1..=steps.len() as i64);
        for (p, n) in data.photos.iter_mut().zip(&steps) {
            // (steps without settings are counted, and cost this test nothing)
            p.history = (0..*n as i64 - 1).map(|i| row(json!({"id_local": i}))).collect();
            p.snapshots = vec![row(json!({"id_local": 1}))];
        }
        let ended = import(&mut s, &data, true);
        let made: Vec<usize> = s.catalog.import(ended.import).unwrap().chunks.values().map(|c| c.photos.len()).filter(|n| *n > 0).collect();
        assert_eq!(made, chunks, "{steps:?}");
    }
}

#[test]
fn images_are_taken_in_the_order_of_their_ids_whatever_order_the_catalog_lists_them_in() {
    let (_dir, mut s) = on_disk("order");
    let mut data = catalog_of(vec![plain(9, 3, 1), plain(7, 0, 2), plain(3, 0, 3), plain(-4, 0, 4), plain(5, 7, 5)]);
    data.photos[3].path = "/lr/neg.jpg".into();
    let ended = streamed(&mut s, &data, false, &ImportIndex::default(), 1);
    assert_eq!(ended.end, End::Complete);
    assert_eq!(rows_of(&s, ended.import).iter().map(|r| r.source_id).collect::<Vec<_>>(), [-4, 3, 7, 5, 9]);
}

// ---- what is reported

#[test]
fn an_image_that_is_left_out_gets_a_row_and_a_line_and_so_do_its_copies() {
    let (_dir, mut s) = on_disk("left-out");
    let mut data = masters([1, 2, 3]);
    data.photos.extend([plain(4, 2, 1), plain(5, 3, 1)]);
    data.photos[1].original = Original::Refused("it is on another computer".into());
    data.photos[2].path = "/lr/start.lnk".into();
    data.photos[4].path = "/lr/start.lnk".into();
    data.skipped = [
        (20, SkipReason::MissingFile),
        (21, SkipReason::MissingFolder),
        (22, SkipReason::MissingRoot),
        (23, SkipReason::IncompletePath),
        (24, SkipReason::MasterSkipped),
    ]
    .map(|(image, reason)| SkippedImage { image, reason })
    .into();
    let ended = import(&mut s, &data, false);
    assert_eq!(s.catalog.len(), 1);
    let out = |id| (id, false, false, true);
    let left_out = [2, 3, 20, 21, 22, 23, 24, 4, 5];
    assert_eq!(short(&s, ended.import), [vec![(1, true, true, false)], left_out.map(out).into()].concat());
    let said: Vec<(i64, String)> =
        lines(&s, ended.import).iter().map(|l| (l["sourceId"].as_i64().unwrap(), l["kind"].as_str().unwrap().to_string())).collect();
    let kinds = ["pathRefused", "notMedia"].into_iter().chain(["recordIncomplete"; 4]).chain(["masterSkipped"; 3]);
    assert_eq!(said, left_out.into_iter().zip(kinds.map(String::from)).collect::<Vec<_>>());
    // (the same where the reader has left them out already)
    let mut read = data.clone();
    crate::lightroom_catalog::refuse_non_media(&mut read);
    assert_eq!(read.photos.len(), 3);
    let (_dir, mut t) = on_disk("left-out-read");
    let again = import(&mut t, &read, false);
    assert_eq!(rows_of(&t, again.import), rows_of(&s, ended.import));
    // (an image that is there and is named as left out too, as a damaged catalog may have it, is there)
    let mut both = masters([1]);
    both.not_media = [true, false].map(|copy| crate::lightroom_catalog::NotMedia { image: 1, identity: "x".into(), path: "x".into(), copy }).into();
    let (_dir, mut t) = on_disk("left-out-and-there");
    let ended = import(&mut t, &both, false);
    assert_eq!((t.catalog.len(), lines(&t, ended.import).iter().filter(|l| l["type"] == "exception").count()), (1, 0));
}

#[test]
fn what_is_left_out_of_a_photo_is_a_line_of_its_kind_and_an_unknown_setting_is_counted() {
    let (_dir, mut s) = on_disk("lines");
    let mut data = masters(1..=7);
    let bad = |n| vec![row(json!({"id_local": 1, "dateCreated": 1.0, "name": "x", "text": n}))];
    data.photos[0].xmp = "<broken".into();
    data.photos[1].settings = "not lua {".into();
    data.photos[2].history = bad("not lua {");
    data.photos[3].snapshots = bad("not lua {");
    data.photos[4].image.insert("captureTime".into(), json!("2026-02-30T10:00:00"));
    data.photos[5].image.insert("touchTime".into(), json!("text"));
    data.photos[6].settings = "s = { Exposure2012 = 1, NotASettingOfOurs = 3 }".into();
    let ended = import(&mut s, &data, false);
    let all = lines(&s, ended.import);
    let mut said: Vec<(i64, &str)> =
        all.iter().filter(|l| l["type"] == "exception").map(|l| (l["sourceId"].as_i64().unwrap(), l["kind"].as_str().unwrap())).collect();
    said.dedup();
    let want = ["packetUnreadable", "settingsUnreadable", "historyStepsLeftOut", "snapshotsLeftOut", "captureTimeInvalid", "editTimeMissing"];
    assert_eq!(said, (1..).zip(want).collect::<Vec<_>>());
    let counted: Vec<_> = all.iter().filter(|l| l["type"] == "counter").map(|l| (&l["kind"], &l["field"], &l["count"], &l["examples"][0])).collect();
    assert_eq!(counted, [(&json!("settingUnsupported"), &json!("NotASettingOfOurs"), &json!(1), &json!("0007.jpg"))]);
    // (nothing new is said of a photo that the import finds as it left it)
    let again = import(&mut s, &data, true);
    assert_eq!((lines(&s, again.import).len(), short(&s, again.import).len()), (0, 0));
}

#[test]
fn a_capture_time_of_the_library_s_own_that_is_no_date_stays_and_is_named_once() {
    let (_dir, mut s) = on_disk("own-time");
    let data = masters(1..=1);
    import(&mut s, &data, false);
    let id = at_path(&s, "/lr/0001.jpg")[0];
    let mut p = (**s.catalog.photo(id).unwrap()).clone();
    p.captured = Some("1983 or so".into());
    s.commit("Edit", s.catalog.replace_photo_ops(p).unwrap()).unwrap();
    let before = dump(&s.catalog);
    // (a library whose rows are gone, so that the photo is met for the first time)
    let (_dir2, mut t) = on_disk("own-time-2");
    t.commit("Add", Op::AddPhoto { photo: Box::new((**s.catalog.photo(id).unwrap()).clone()) }).unwrap();
    t.persist().unwrap();
    let ended = import(&mut t, &data, false);
    assert_eq!(dump(&t.catalog), before);
    assert_eq!(short(&t, ended.import), [(1, true, false, false)]);
    assert_eq!(lines(&t, ended.import)[0]["kind"], json!(ExceptionKind::LibraryCaptureTimeKept));
    let ended = import(&mut t, &data, true);
    assert_eq!((short(&t, ended.import).len(), lines(&t, ended.import).len()), (0, 0));
}

// ---- edit dates, defaults

#[test]
fn an_update_without_an_edit_time_keeps_the_date_a_photo_has_and_gives_one_to_a_photo_without() {
    let mut data = masters(1..=1);
    data.photos[0].image.insert("touchTime".into(), json!("text"));
    for (has, want) in [(None, NOW), (Some("2026-01-01T00:00:00"), "2026-01-01T00:00:00")] {
        let (_dir, mut s) = on_disk("untimed");
        let id = add(&mut s, "/lr/0001.jpg");
        let mut p = (**s.catalog.photo(id).unwrap()).clone();
        p.edited = has.map(String::from);
        s.commit("Edit", s.catalog.replace_photo_ops(p).unwrap()).unwrap();
        import(&mut s, &data, true);
        assert_eq!(s.catalog.photo(id).unwrap().edited.as_deref(), Some(want));
        // (at another time, or every import would find it changed)
        s.clock = Box::new(|| "2027-01-01T00:00:00".into());
        let before = dump(&s.catalog);
        import(&mut s, &data, true);
        assert_eq!(dump(&s.catalog), before);
    }
}

#[test]
fn a_default_changed_during_the_import_does_not_split_it() {
    let (_dir, mut s) = on_disk("defaults");
    s.import_defaults.copyright = "Before".into();
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    run.set_chunk_rows(2);
    let mut source = source(&s, &masters(1..=4));
    run.step(&mut s, TurnHost::Frame, &mut source);
    s.import_defaults.copyright = "After".into();
    s.clock = Box::new(|| "2027-01-01T00:00:00".into());
    finish(&mut s, &mut run, &mut source);
    let of: BTreeSet<(&str, &str)> = s.catalog.photos().map(|p| (p.meta.copyright.as_str(), p.imported.as_str())).collect();
    assert_eq!(of, [("Before", NOW)].into());
}

// ---- a user who changes the library under the import

#[test]
fn a_photo_added_between_two_turns_is_matched_and_not_added_twice() {
    let (_dir, mut s) = on_disk("added-between");
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    run.set_chunk_rows(2);
    let mut source = source(&s, &masters(1..=6));
    run.step(&mut s, TurnHost::Frame, &mut source);
    let mine = add(&mut s, "/lr/0005.jpg");
    assert_eq!(finish(&mut s, &mut run, &mut source).end, End::Complete);
    assert_eq!((s.catalog.len(), at_path(&s, "/lr/0005.jpg")), (6, vec![mine]));
    assert_eq!(s.catalog.photo(mine).unwrap().rating, 3);
}

#[test]
fn a_photo_that_has_gone_or_moved_since_the_first_ask_is_no_match_and_another_with_its_path_is() {
    let (_dir, mut s) = on_disk("gone-between");
    // two photos of the user's with one path: the newer one is found; and one that is given another file
    let (old, new) = (add(&mut s, "/lr/0005.jpg"), add(&mut s, "/lr/0005.jpg"));
    let moved = add(&mut s, "/lr/0006.jpg");
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    run.set_chunk_rows(2);
    let mut source = source(&s, &masters(1..=6));
    run.step(&mut s, TurnHost::Frame, &mut source);
    s.commit("Remove", Op::RemovePhoto { id: new }).unwrap();
    let mut p = (**s.catalog.photo(moved).unwrap()).clone();
    p.source = Source::File { path: "/elsewhere/0006.jpg".into() };
    s.commit("Move", s.catalog.replace_photo_ops(p).unwrap()).unwrap();
    assert_eq!(finish(&mut s, &mut run, &mut source).end, End::Complete);
    assert_eq!(at_path(&s, "/lr/0005.jpg"), [old]);
    assert_eq!(s.catalog.photo(old).unwrap().rating, 3);
    assert_eq!(s.catalog.photo(moved).unwrap().rating, 0);
    assert_eq!(s.catalog.len(), 7);
}

#[test]
fn a_copy_whose_original_is_deleted_before_its_turn_is_left_out_and_said_so() {
    let (_dir, mut s) = on_disk("master-gone");
    let mut data = masters(1..=2);
    data.photos.extend([plain(3, 1, 1), plain(4, 2, 1)]);
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    let mut source = source(&s, &data);
    assert_eq!(run.step(&mut s, TurnHost::Frame, &mut source), Step::Progress(Progress::Chunk { phase: Phase::Masters, units: 2 }));
    let gone = at_path(&s, "/lr/0001.jpg")[0];
    s.commit("Remove", Op::RemovePhoto { id: gone }).unwrap();
    // (and the other original is edited: its copy is made from it as it is, but has a rating of its own)
    let kept = at_path(&s, "/lr/0002.jpg")[0];
    let mut p = (**s.catalog.photo(kept).unwrap()).clone();
    p.meta.title = "A title".into();
    s.commit("Edit", s.catalog.replace_photo_ops(p).unwrap()).unwrap();
    assert_eq!(finish(&mut s, &mut run, &mut source).end, End::Complete);
    assert_eq!(short(&s, run.import())[2..], [(3, false, false, true), (4, true, true, false)]);
    assert_eq!(lines(&s, run.import())[0]["kind"], json!(ExceptionKind::MasterSkipped));
    let copy = s.catalog.photos().find(|p| p.copy_of == Some(kept)).unwrap();
    assert_eq!((copy.meta.title.as_str(), copy.rating), ("A title", 1));
}

#[test]
fn a_photo_edited_or_deleted_between_the_plan_and_the_turn_is_planned_again() {
    for delete in [false, true] {
        let (_dir, mut s) = on_disk("plan-turn");
        let mine = add(&mut s, "/lr/0002.jpg");
        let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
        let then = move |cat: &mut Catalog| {
            let mut p = (**cat.photo(mine).unwrap()).clone();
            p.meta.title = "A title".into();
            let op = if delete { Op::RemovePhoto { id: mine } } else { cat.replace_photo_ops(p).unwrap() };
            cat.apply(op).unwrap();
        };
        let mut source = Between { inner: source(&s, &masters(1..=3)), then: Some(then) };
        let ended = finish(&mut s, &mut run, &mut source);
        assert_eq!((ended.end, ended.counts.replans, s.catalog.len()), (End::Complete, 1, 3), "{delete}");
        let p = s.catalog.photo(at_path(&s, "/lr/0002.jpg")[0]).unwrap();
        assert_eq!((p.id == mine, p.meta.title.as_str(), p.rating), (!delete, if delete { "" } else { "A title" }, 3));
    }
}

// ---- hostile catalogs

#[test]
fn a_catalog_that_contradicts_itself_is_refused_before_anything_is_written() {
    let (_dir, s) = on_disk("contradicts");
    let refused = |photos| LightroomStream::new(&s, catalog_of(photos), ImportIndex::default()).is_err();
    assert!(refused(vec![plain(1, 0, 1), plain(1, 0, 2)]), "two images with one id");
    assert!(refused(vec![plain(1, 0, 1), plain(2, 3, 1)]), "a copy of nothing");
    assert!(refused(vec![plain(1, 0, 1), plain(2, 1, 1), plain(3, 2, 1)]), "a copy of a copy");
    assert!(refused(vec![plain(1, 1, 1)]), "a copy of itself");
    assert!(!refused(vec![]));
}

#[test]
fn hostile_values_neither_panic_nor_end_the_import() {
    let (_dir, mut s) = on_disk("hostile");
    let mut data = masters([i64::MIN, 0, 1, i64::MAX]);
    for (n, p) in data.photos.iter_mut().enumerate() {
        p.path = format!("/lr/h{n}.jpg");
        p.uuid = if n % 2 == 0 { String::new() } else { "same".into() };
        p.image.insert("rating".into(), json!(1e300));
        p.image.insert("touchTime".into(), json!(1e300));
        p.image.insert("fileWidth".into(), json!(-1e300));
        p.settings = "s = { Exposure2012 = 1e999, CropLeft = -1e300, CropRight = 1e300 }".into();
        p.xmp = packet_of("exif:GPSLatitude=\"NaN\" exif:GPSLongitude=\"inf\" crs:Exposure2012=\"NaN\" xmp:Rating=\"NaN\"");
    }
    let ended = import(&mut s, &data, true);
    assert_eq!((s.catalog.len(), short(&s, ended.import).len()), (4, 4));
    let before = dump(&s.catalog);
    import(&mut s, &data, true);
    assert_eq!(dump(&s.catalog), before);
}

// ---- stopped and continued

/// A library that has some of the photos, and a catalog with every kind of image: new, there and to be updated, there and
/// unchanged, left out, copies of each.
fn kinds(tag: &str) -> (lcc_testkit::TempDir, Session, CatalogImport) {
    let (dir, mut s) = on_disk(tag);
    let mut data = masters(1..=9);
    data.photos.extend([plain(10, 1, 1), plain(11, 4, 1), plain(12, 5, 1), plain(13, 9, 1), plain(14, 1, 2)]);
    data.photos[4].original = Original::Refused("it is on another computer".into());
    data.photos[5].xmp = "<broken".into();
    // Set (1) with Trip (2), which is there with one of its photos, a smart collection (3) that tests it and a print (4);
    // a collection of only new photos (5), a smart collection without rules (6); three stacks, one of a single photo.
    let kinds = ["group", "collection", "smart_collection"].map(|k| format!("com.adobe.ag.library.{k}"));
    for (id, name, kind, parent) in [
        (1, "Set", &*kinds[0], 0),
        (2, "Trip", &*kinds[1], 1),
        (3, "Best", &*kinds[2], 1),
        (4, "Print", "com.adobe.ag.print", 1),
        (5, "New", &*kinds[1], 0),
        (6, "Lost", &*kinds[2], 0),
    ] {
        data.collections.push(row(json!({"id_local": id, "name": name, "creationId": kind, "parent": parent})));
    }
    data.collection_content.push(row(json!({"collection": 3, "owningModule": "ag.library.smart_collection", "content": RULES[1]})));
    data.collection_content.push(row(json!({"collection": 4, "owningModule": "com.adobe.ag.print", "content": PRINTS[0]})));
    for (at, (id, image)) in [(2, 7), (2, 1), (2, 10), (2, 3), (4, 3), (4, 1), (5, 1), (5, 2), (5, 5), (6, 8)].into_iter().enumerate() {
        data.members.push(row(json!({"collection": id, "image": image, "positionInCollection": format!("{at:02}")})));
    }
    for (stack, image, position) in [(1, 1, 1), (1, 10, 2), (2, 5, 1), (2, 6, 2), (3, 7, 2), (3, 8, 1)] {
        data.stacks.push(row(json!({"stack": stack, "image": image, "position": position, "collapsed": 1})));
    }
    for (collection, label) in [(1, lcc_catalog::ColorLabel::Red), (2, lcc_catalog::ColorLabel::Green), (3, lcc_catalog::ColorLabel::Blue)] {
        data.collection_labels.push(CollectionLabel { collection, label });
    }
    // (the photos 7, 8 and 9 and the copy 13 as the catalog has them, and the album Trip, from an import before)
    let mut some = data.clone();
    some.collections.retain(|c| c["id_local"] == json!(2));
    some.stacks.clear();
    some.collection_labels.clear();
    some.photos.retain(|p| [7, 8, 9, 13].contains(&p.source_id));
    in_one_step(&mut s, &some, true, &mut ImportIndex::default());
    // (and two that are the user's, one of them edited)
    add(&mut s, "/lr/0003.jpg");
    let mine = add(&mut s, "/lr/0004.jpg");
    let mut p = (**s.catalog.photo(mine).unwrap()).clone();
    p.meta.title = "Mine".into();
    s.commit("Edit", s.catalog.replace_photo_ops(p).unwrap()).unwrap();
    s.persist().unwrap();
    (dir, s, data)
}

/// The source for the catalog of [`kinds`]: its album Trip is known by the index.
fn source_of_kinds(s: &Session, data: &CatalogImport) -> LightroomStream {
    let trip = s.catalog.albums().filter(|a| a.name == "Trip").map(|a| a.id.0).min().expect("the album");
    let mut index = ImportIndex::default();
    index.collections.insert(crate::lightroom_catalog::collection_key(SOURCE, 2), trip);
    LightroomStream::new(s, data.clone(), index).unwrap()
}

/// Continue (or begin) the import of `data` and finish it, in chunks of two images.
fn on_to_the_end(s: &mut Session, data: &CatalogImport) -> Ended {
    s.clock = Box::new(|| NOW.into());
    let unfinished = s.unfinished_imports().first().map(|b| b.import);
    let mut run = match unfinished {
        Some(id) => s.continue_import(id, continue_source(true), RunOptions::default()).expect("it continues"),
        None => s.begin_import(begin_source(true), RunOptions::default()).expect("an import begins"),
    };
    run.set_chunk_rows(2);
    let mut source = source_of_kinds(s, data);
    finish(s, &mut run, &mut source)
}

/// The library an undisturbed import leaves, its rows, and every fault point it passes.
fn undisturbed() -> (Value, Value, Vec<(&'static str, usize)>) {
    let (_dir, mut s, data) = kinds("ref");
    fault::start_listing();
    let ended = on_to_the_end(&mut s, &data);
    let passed = numbered(fault::take_passed());
    assert_eq!(ended.end, End::Complete, "{ended:?}");
    assert!(ended.counts.chunks > 6);
    (canonical(&s.catalog), rows(&s.catalog), passed)
}

fn is_complete(s: &Session) -> bool {
    s.catalog.imports().values().any(|r| r.header.status == ImportStatus::Complete)
}

fn sweep(sweep: Sweep) {
    let (want, want_rows, all) = undisturbed();
    // (every day only the plain failure: what a panic and a full drive do is the run's, and its own tests')
    for (point, nth, action) in faults(&all, sweep).into_iter().filter(|(_, _, a)| sweep == Sweep::Every || *a == Action::Fail) {
        let what = format!("{point}#{nth} {action:?}");
        let (dir, mut s, data) = kinds("fault");
        fault::arm_point(point, nth, action);
        let ended = on_to_the_end(&mut s, &data);
        fault::disarm_points();
        drop(s);
        let mut s = reopen(&dir);
        if !is_complete(&s) {
            let again = on_to_the_end(&mut s, &data);
            assert_eq!(again.end, End::Complete, "{what}: {again:?} after {:?}", ended.end);
        }
        assert_eq!(canonical(&s.catalog), want, "{what}");
        assert_eq!(rows(&s.catalog), want_rows, "{what}");
    }
}

#[test]
fn a_catalog_whose_import_fails_at_a_point_and_is_continued_gives_the_same_library() {
    sweep(Sweep::Some);
}

#[test]
#[ignore = "takes minutes: every pass of every point"]
fn a_catalog_whose_import_fails_at_any_point_and_is_continued_gives_the_same_library() {
    sweep(Sweep::Every);
}

const CHILD: &str = "import_run::tests::lightroom::child_that_ends_at_a_point";

#[test]
fn a_catalog_whose_import_ends_with_the_process_and_is_continued_gives_the_same_library() {
    let (want, want_rows, all) = undisturbed();
    for (point, nth) in first_middle_last(&all) {
        let (dir, s, data) = kinds("kill");
        drop(s);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CHILD, "--ignored", "--test-threads=1", "--nocapture"])
            .env("LIGHTROOM_KILL_DIR", dir.path())
            .env("LIGHTROOM_KILL_POINT", point)
            .env("LIGHTROOM_KILL_NTH", nth.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(!status.success(), "{point}#{nth}: the child was to end there");
        let mut s = reopen(&dir);
        if !is_complete(&s) {
            let again = on_to_the_end(&mut s, &data);
            assert_eq!(again.end, End::Complete, "{point}#{nth}: {again:?}");
        }
        assert_eq!(canonical(&s.catalog), want, "{point}#{nth}");
        assert_eq!(rows(&s.catalog), want_rows, "{point}#{nth}");
    }
}

/// The child: opens the library the parent made, arms an abort at the point, and runs the import.
#[test]
#[ignore = "the child of a_catalog_whose_import_ends_with_the_process_and_is_continued_gives_the_same_library"]
fn child_that_ends_at_a_point() {
    let (Some(dir), Some(point), Some(nth)) =
        (std::env::var_os("LIGHTROOM_KILL_DIR"), std::env::var("LIGHTROOM_KILL_POINT").ok(), std::env::var("LIGHTROOM_KILL_NTH").ok())
    else {
        return;
    };
    let (_dir, _s, data) = kinds("child");
    let mut s = Session::new().with_fs();
    s.open_library(&dir, false).unwrap();
    let point: &'static str = Box::leak(point.into_boxed_str());
    fault::arm_point(point, nth.parse().unwrap(), Action::Abort);
    let ended = on_to_the_end(&mut s, &data);
    panic!("the process was to end at `{point}`, and the run ended {ended:?}");
}

#[test]
fn a_refused_image_that_is_left_out_takes_its_copies_with_it_and_everything_else_comes_in() {
    let (_dir, mut s) = on_disk("refused-image");
    add(&mut s, "/mine/own.jpg");
    let mut data = masters(1..=4);
    data.photos.extend([plain(5, 3, 1), plain(6, 4, 1)]);
    let skip = RunOptions { on_rejected: OnRejected::Skip, skip_record: None };
    crate::lightroom_stream::refused::IMAGE.set(Some(3));
    let mut run = s.begin_import(begin_source(false), skip).unwrap();
    run.set_chunk_rows(100);
    let mut stream = source(&s, &data);
    let ended = finish(&mut s, &mut run, &mut stream);
    assert_eq!((&ended.end, ended.counts.skipped), (&End::Complete, 1), "{ended:?}");
    let want = [(1, true), (2, true), (3, false), (4, true), (5, false), (6, true)];
    assert_eq!(short(&s, ended.import), want.map(|(id, came)| (id, came, came, !came)));
    let said: Vec<(i64, String)> = lines(&s, ended.import)
        .iter()
        .filter(|l| l["type"] == "exception")
        .map(|l| (l["sourceId"].as_i64().unwrap(), l["kind"].as_str().unwrap().into()))
        .collect();
    assert_eq!(said, [(3, "applyRejected".to_string()), (5, "masterSkipped".to_string())]);
    // stopped at instead, and continued without it by a reader that knows only the rows: the same
    let (_dir, mut t) = on_disk("refused-image-continued");
    add(&mut t, "/mine/own.jpg");
    let mut run = t.begin_import(begin_source(false), RunOptions::default()).unwrap();
    let mut stream = source(&t, &data);
    let stopped = finish(&mut t, &mut run, &mut stream);
    assert_eq!(stopped.rejected.map(|r| r.source_id), Some(3));
    drop(run);
    let skip = RunOptions { on_rejected: OnRejected::Stop, skip_record: Some(SkipRecord { phase: Phase::Masters, source_id: 3 }) };
    let mut run = t.continue_import(stopped.import, continue_source(false), skip).unwrap();
    let mut stream = source(&t, &data);
    assert_eq!(finish(&mut t, &mut run, &mut stream).end, End::Complete);
    crate::lightroom_stream::refused::IMAGE.set(None);
    assert_eq!(short(&t, stopped.import), short(&s, ended.import));
    assert_eq!(t.catalog.len(), s.catalog.len());
}

/// The photo gets its path from the user while the import runs: it is the one, and no second record of the file is made.
#[test]
fn a_photo_relinked_to_the_path_of_an_image_between_two_turns_is_matched_and_not_added_twice() {
    let (_dir, mut s) = on_disk("relinked-between");
    let mine = add(&mut s, "/elsewhere/five.jpg");
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    run.set_chunk_rows(2);
    let mut source = source(&s, &masters(1..=6));
    run.step(&mut s, TurnHost::Frame, &mut source);
    let to = Source::File { path: "/lr/0005.jpg".into() };
    s.commit("Relink", Op::Relink { id: mine, file_name: "0005.jpg".into(), source: to, format: None }).unwrap();
    assert_eq!(finish(&mut s, &mut run, &mut source).end, End::Complete);
    assert_eq!((s.catalog.len(), at_path(&s, "/lr/0005.jpg")), (6, vec![mine]));
    assert_eq!(s.catalog.photo(mine).unwrap().rating, 3);
}

/// A photo deleted for good before the import comes back by an undo while it runs, with the id it had.
#[test]
fn a_photo_that_an_undo_brings_back_between_two_turns_is_matched_and_not_added_twice() {
    let (_dir, mut s) = on_disk("undone-between");
    // (photos that the catalog has nothing to add to; 6 is the last one there while 5 is deleted)
    in_one_step(&mut s, &masters([1, 2, 5, 6]), false, &mut ImportIndex::default());
    s.persist().unwrap();
    let mine = at_path(&s, "/lr/0005.jpg")[0];
    s.commit("Remove", Op::RemovePhoto { id: mine }).unwrap();
    let mut data = masters(1..=6);
    // (the first two have copies, so their rows are a chunk of their own)
    data.photos.extend([plain(11, 1, 1), plain(12, 2, 1)]);
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    run.set_chunk_rows(2);
    let mut source = source(&s, &data);
    // (nothing is added or changed yet, so the deletion can still be undone)
    run.step(&mut s, TurnHost::Frame, &mut source);
    s.undo_step().unwrap();
    assert!(s.catalog.photo(mine).is_some());
    assert_eq!(finish(&mut s, &mut run, &mut source).end, End::Complete);
    assert_eq!((s.catalog.len(), at_path(&s, "/lr/0005.jpg")), (6 + 2, vec![mine]));
}
