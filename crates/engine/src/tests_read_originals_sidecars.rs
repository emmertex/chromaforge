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
        s.catalog.apply(Op::SetXmpStamp { id: stamped, stamp: Some(XmpStamp { fingerprint: 7, file: None, disagrees: false }) }).unwrap();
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

#[allow(dead_code)]
fn status(s: &Session, id: PhotoId) -> XmpStatus {
    s.xmp_status(id)
}

#[allow(dead_code)]
fn is_video(p: &Photo) -> bool {
    p.kind == MediaKind::Video
}
