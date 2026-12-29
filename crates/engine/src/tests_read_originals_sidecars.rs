//! Originals read after a catalog import (`library.readOriginals`) and the sidecars beside them: the command never
//! writes a sidecar, the sidecars are compared with the catalog's values as an import that reads at once does, and
//! automatic writing leaves a photo alone until its original has been read.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lcc_catalog::{MediaKind, Op, Photo, PhotoId, Source, XmpStamp, XmpStatus};
use serde_json::json;

use crate::Session;
use crate::tests_xmp::{temp_dir, write_png};

/// What the catalog says of every photo of the fixture.
const CATALOG_RATING: u8 = 4;

fn packet(rating: u8) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="{rating}"/></rdf:RDF></x:xmpmeta>"#
    )
}

/// A packet cut off in the middle, as one another app is still writing.
const CUT_OFF: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rat"#;

/// A library as a catalog import that reads its originals later leaves it: photos added from the catalog alone (no
/// content hash, no XMP stamp), their files and sidecars beside them.
struct Later {
    s: Session,
    dir: lcc_testkit::TempDir,
    /// The sidecar says what the catalog says.
    agree: PhotoId,
    /// The sidecar says another rating.
    differ: PhotoId,
    /// No sidecar.
    bare: PhotoId,
    /// A sidecar that can't be read.
    cut_off: PhotoId,
    /// Its sidecar says another rating, and it has a stamp already.
    stamped: PhotoId,
}

impl Later {
    fn new(tag: &str, auto_write: bool) -> Later {
        let dir = temp_dir(tag);
        let mut s = Session::new().with_fs();
        let mut add = |name: &str, seed: u8, sidecar: Option<String>| -> PhotoId {
            let file = dir.join(format!("{name}.png"));
            write_png(&file, seed);
            if let Some(x) = sidecar {
                std::fs::write(dir.join(format!("{name}.xmp")), x).unwrap();
            }
            let id = s.catalog.alloc_photo_id();
            let mut p = Photo::new(id, Source::File { path: file.to_string_lossy().into() }, &format!("{name}.png"), "PNG", 40, 24, "2026-01-01");
            p.rating = CATALOG_RATING;
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            id
        };
        let agree = add("agree", 1, Some(packet(CATALOG_RATING)));
        let differ = add("differ", 2, Some(packet(CATALOG_RATING + 1)));
        let bare = add("bare", 3, None);
        let cut_off = add("cut_off", 4, Some(CUT_OFF.to_string()));
        let stamped = add("stamped", 5, Some(packet(CATALOG_RATING + 1)));
        s.catalog
            .apply(Op::SetXmpStamp {
                id: stamped,
                stamp: Some(XmpStamp { fingerprint: 7, file: None, disagrees: false, rule: 0, stated: 0, stated_in: 0 }),
            })
            .unwrap();
        // the camera is a field the catalog leaves empty and reading the file fills in: an edit the sidecar carries
        let real = s.media.file_probe.clone().expect("file access");
        s.media.file_probe = Some(Arc::new(move |path: &str| {
            let mut info = real(path)?;
            info.meta.camera = "Fixture Camera".into();
            Ok(info)
        }));
        s.xmp.auto_write = auto_write;
        Later { s, dir, agree, differ, bare, cut_off, stamped }
    }

    fn sidecar(&self, id: PhotoId) -> PathBuf {
        let name = self.s.catalog.photo(id).unwrap().file_name.clone();
        self.dir.join(Path::new(&name).with_extension("xmp"))
    }

    fn ids(&self) -> [PhotoId; 5] {
        [self.agree, self.differ, self.bare, self.cut_off, self.stamped]
    }

    /// Every sidecar of the fixture as it is on disk now (`None`: there is none).
    fn sidecars(&self) -> Vec<Option<Vec<u8>>> {
        self.ids().iter().map(|id| std::fs::read(self.sidecar(*id)).ok()).collect()
    }

    fn read(&mut self) -> serde_json::Value {
        let r = self.s.execute("library.readOriginals", &json!({})).unwrap();
        assert_eq!(r["remaining"], 0, "{r}");
        r
    }
}

/// With automatic writing on, `library.readOriginals` writes no sidecar: what it fills in (the camera here) would
/// otherwise put the catalog's values over Lightroom's sidecars, or make one for a photo that had none.
#[test]
fn reading_originals_never_writes_a_sidecar() {
    for background in [false, true] {
        let mut f = Later::new(&format!("later-never-writes-{background}"), true);
        f.s.set_background_sidecar_writes(background);
        let before = f.sidecars();
        let r = f.read();
        f.s.flush_sidecar_writes();
        assert_eq!(r["updated"].as_array().map(Vec::len), Some(5), "every original was read: {r}");
        assert!(f.ids().iter().all(|id| f.s.catalog.photo(*id).unwrap().meta.camera == "Fixture Camera"), "the read changed what a sidecar carries");
        assert!(f.sidecars() == before, "background = {background}: no sidecar was written, none was made");
        assert_eq!(f.s.unsaved_sidecars(), 0);
        f.s.set_background_sidecar_writes(false);
    }
}

/// Reading an original also reads its sidecar and compares it with the catalog's values, as an import that reads at
/// once does: in step where they agree, a conflict where the sidecar says something else, no status where there is no
/// sidecar. A photo that has a stamp keeps it. The catalog's values stay as they are.
#[test]
fn a_later_read_compares_sidecars_with_the_catalog() {
    let mut f = Later::new("later-compare", false);
    let before = f.sidecars();
    let r = f.read();
    assert_eq!(r["sidecarsDisagree"], 1, "{r}");
    let st = |id| f.s.xmp_status(id);
    assert_eq!(st(f.agree), XmpStatus::InSync);
    assert_eq!(st(f.differ), XmpStatus::Conflict);
    assert_eq!(st(f.bare), XmpStatus::Unknown);
    assert!(f.s.catalog.photo(f.bare).unwrap().xmp.is_none(), "a photo without a sidecar stays unstamped");
    // a sidecar that can't be read is neither a disagreement nor left out: it shows as changed in the catalog, as
    // after an import that reads at once (it is not claimed to be in step with what was not read)
    assert_eq!(st(f.cut_off), XmpStatus::ChangedInCatalog);
    assert!(!f.s.catalog.photo(f.cut_off).unwrap().xmp.unwrap().disagrees);
    // the stamp it had is the one it keeps, though its sidecar says another rating
    let kept = f.s.catalog.photo(f.stamped).unwrap().xmp;
    assert_eq!(kept, Some(XmpStamp { fingerprint: 7, file: None, disagrees: false, rule: 0, stated: 0, stated_in: 0 }));
    assert!(f.sidecars() == before, "reading changes no sidecar");
    assert_eq!(f.s.catalog.photo(f.differ).unwrap().rating, CATALOG_RATING, "the catalog's values stay");
    // nothing reads the conflict automatically; Read Metadata from File settles it with the sidecar's values
    f.s.selection.ids = vec![f.differ];
    f.s.execute("photo.readMetadataFromFile", &json!({"ids": [f.differ.0]})).unwrap();
    assert_eq!(f.s.catalog.photo(f.differ).unwrap().rating, CATALOG_RATING + 1);
    assert_eq!(f.s.xmp_status(f.differ), XmpStatus::InSync);
}

/// The sidecar is recorded as it was when it was read: one another app saves before the results are applied is not
/// taken for read, it shows as changed on disk.
#[test]
fn a_sidecar_saved_after_it_was_read_is_not_recorded_in_step() {
    use crate::cmd::read_originals as r;
    let mut f = Later::new("later-changed-after-read", false);
    let (batch, next) = r::next_batch(&f.s.catalog, &Default::default(), 256, usize::MAX);
    let plan = r::sidecar_plan(&f.s, &batch);
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut reader = r::OriginalsReader::new(r::file_probe(&f.s).expect("file access"));
    let mut results = reader.read(batch, &next, &cancel, &|_| {});
    let seen = r::read_sidecars(&mut results, &plan, &cancel);
    // another app saves it (a longer file: the size says so whatever the clock does)
    std::fs::write(f.sidecar(f.agree), format!("{}\n<!-- saved elsewhere -->", packet(CATALOG_RATING))).unwrap();
    r::apply(&mut f.s, results, seen).unwrap();
    assert_eq!(f.s.xmp_status(f.agree), XmpStatus::ChangedOnDisk);
    assert_eq!(f.s.xmp_status(f.differ), XmpStatus::Conflict, "the others are as the read left them");
}

/// Stopping the reading between the originals and their sidecars leaves those photos unread: they are listed again, and
/// their sidecars are compared then. A photo whose sidecar isn't looked at (it has a stamp) is recorded as read.
#[test]
fn a_read_stopped_before_the_sidecars_leaves_the_photos_for_the_next_one() {
    use crate::cmd::read_originals as r;
    let mut f = Later::new("later-stopped", false);
    let (batch, next) = r::next_batch(&f.s.catalog, &Default::default(), 256, usize::MAX);
    let plan = r::sidecar_plan(&f.s, &batch);
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut reader = r::OriginalsReader::new(r::file_probe(&f.s).expect("file access"));
    let mut results = reader.read(batch, &next, &cancel, &|_| {});
    assert!(results.iter().all(|(_, info)| info.is_ok()), "every original was read");
    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    let seen = r::read_sidecars(&mut results, &plan, &cancel);
    assert!(seen.is_empty());
    let done = r::apply(&mut f.s, results, seen).unwrap();
    assert_eq!(done.updated, [f.stamped]);
    assert_eq!(r::count_unread(&f.s.catalog), 4);

    f.read();
    assert_eq!(f.s.xmp_status(f.agree), XmpStatus::InSync);
    assert_eq!(f.s.xmp_status(f.differ), XmpStatus::Conflict);
}

impl Later {
    fn edit(&mut self, id: PhotoId, rating: u8) {
        self.s.execute("photo.rate", &json!({"rating": rating, "ids": [id.0]})).unwrap();
        self.s.flush_sidecar_writes();
    }
}

fn read_marker(id: PhotoId) -> Op {
    Op::SetContent { id, width: 40, height: 24, file_size: 1, content_hash: Some("read".into()), preview_only: None, preview_checked: String::new() }
}

/// With automatic writing on, a photo whose original is not read yet is passed over (the sidecar beside it has not
/// been compared with the library): an edit writes nothing, in the command and on the background writer alike. Once
/// the original is read the next edit writes, unless the sidecar disagrees (a conflict, which the edit made before the
/// read has made of it too).
#[test]
fn automatic_writing_waits_until_the_original_is_read() {
    for background in [false, true] {
        let mut f = Later::new(&format!("later-hold-{background}"), true);
        f.s.set_background_sidecar_writes(background);
        let before = f.sidecars();
        for id in [f.agree, f.differ, f.bare, f.cut_off] {
            f.edit(id, 2);
        }
        assert!(f.sidecars() == before, "background = {background}: nothing is written before the original is read");
        assert_eq!(f.s.unsaved_sidecars(), 0, "and nothing waits for a retry");
        assert!(f.s.catalog.photos().all(|p| p.id == f.stamped || p.xmp.is_none()), "no photo was stamped by the edit");

        f.read();
        assert!(f.sidecars() == before, "reading writes nothing either");
        // the edit made before the read differs from the sidecar that agreed with the catalog before it
        assert_eq!(f.s.xmp_status(f.agree), XmpStatus::Conflict);
        assert_eq!(f.s.xmp_status(f.differ), XmpStatus::Conflict);

        // after the read: a photo without a sidecar gets one at its next edit, with the earlier edit in it
        f.edit(f.bare, 3);
        let written = std::fs::read_to_string(f.sidecar(f.bare)).expect("a sidecar after the read");
        assert!(written.contains("<xmp:Rating>3</xmp:Rating>"), "{written}");
        // a conflict is left as it is, edit after edit
        let before = f.sidecars();
        f.edit(f.agree, 5);
        f.edit(f.differ, 1);
        assert!(f.sidecars()[..2] == before[..2], "background = {background}: a conflicting sidecar is not written over");
        f.s.set_background_sidecar_writes(false);
    }
}

/// Save Metadata to File is the person's own command: it writes before the original is read, and the photo is then in
/// step with what it wrote.
#[test]
fn save_metadata_to_file_writes_before_the_original_is_read() {
    let mut f = Later::new("later-hold-explicit", true);
    f.edit(f.bare, 2);
    assert!(!f.sidecar(f.bare).exists());
    f.s.selection.ids = vec![f.bare];
    f.s.execute("photo.saveMetadataToFile", &json!({"ids": [f.bare.0]})).unwrap();
    let written = std::fs::read_to_string(f.sidecar(f.bare)).expect("the explicit save wrote");
    assert!(written.contains("<xmp:Rating>2</xmp:Rating>"), "{written}");
    assert_eq!(f.s.xmp_status(f.bare), XmpStatus::InSync);
}

/// Photos that are never "unread" are written as before: one whose original was read, and a video (its probe need not
/// hash it).
#[test]
fn read_photos_and_videos_are_written_as_before() {
    let mut f = Later::new("later-hold-exempt", true);
    f.s.catalog.apply(read_marker(f.bare)).unwrap();
    f.edit(f.bare, 2);
    assert!(std::fs::read_to_string(f.sidecar(f.bare)).unwrap().contains("<xmp:Rating>2</xmp:Rating>"));
    f.s.catalog.apply(Op::SetKind { id: f.cut_off, kind: MediaKind::Video, format: "MP4".into() }).unwrap();
    std::fs::remove_file(f.sidecar(f.cut_off)).unwrap();
    f.edit(f.cut_off, 2);
    assert!(f.sidecar(f.cut_off).exists(), "a video has no content hash to wait for");
}

/// A photo that is only browsed was never a catalog's: with sidecars for browsed photos on it is written at once, whether
/// or not the browse recorded a content hash for it (nothing would read it later).
#[test]
fn a_browsed_photo_without_a_hash_is_written_at_once() {
    for background in [false, true] {
        let mut f = Later::new(&format!("later-hold-browsed-{background}"), true);
        f.s.xmp.write_browsed = true;
        f.s.set_background_sidecar_writes(background);
        let file = f.dir.join("browsed.png");
        write_png(&file, 9);
        let id = f.s.catalog.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: file.to_string_lossy().into() }, "browsed.png", "PNG", 40, 24, "2026-01-01");
        p.local = true;
        f.s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        f.edit(id, 2);
        f.s.set_background_sidecar_writes(false);
        let written = std::fs::read_to_string(f.sidecar(id)).expect("a browsed photo's sidecar");
        assert!(written.contains("<xmp:Rating>2</xmp:Rating>"), "background = {background}: {written}");
    }
}

/// What a sidecar says that cannot be carried over whole is said when it is compared, as by every reader of sidecars.
#[test]
fn a_later_read_reports_what_a_sidecar_could_not_carry_over() {
    let mut f = Later::new("later-warnings", false);
    let meta = lcc_meta::Metadata { rating: Some(CATALOG_RATING as i8), ..Default::default() };
    std::fs::write(f.sidecar(f.agree), lcc_meta::write_xmp(&meta, Some(r#"{"light": "bright", "effects": {"clarity": 40}}"#))).unwrap();
    let r = f.read();
    let w = r["warnings"].as_array().unwrap_or_else(|| panic!("no warnings: {r}"));
    assert_eq!(w.len(), 1, "{r}");
    assert_eq!((w[0]["code"].clone(), w[0]["photo"].clone()), (json!("settingsUnreadable"), json!(f.agree.0)), "{r}");
    // (and no key where there is nothing to say)
    assert!(Later::new("later-no-warnings", false).read().get("warnings").is_none());
}

/// Whoever applies what was read: nothing is filled in while an import is not over.
#[test]
fn what_was_read_is_not_applied_while_an_import_is_not_finished() {
    let mut f = Later::new("later-unfinished", false);
    let listed = crate::cmd::read_originals::unread(&f.s.catalog, &Default::default(), 10);
    let probe = f.s.media.file_probe.clone().unwrap();
    let results: Vec<_> = listed.into_iter().map(|u| (u.clone(), probe(&u.path))).collect();
    f.s.catalog.apply(crate::tests_import_ops::chunk()).unwrap();
    let was = f.s.catalog.photo(f.agree).unwrap().clone();
    assert!(crate::cmd::read_originals::apply(&mut f.s, results, Vec::new()).is_err());
    assert_eq!(f.s.catalog.photo(f.agree).unwrap(), &was);
}
