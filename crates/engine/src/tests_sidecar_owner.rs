//! One rule for which XMP sidecar is whose, used by Import → Move, Delete from Disk and sidecar reads and saves (issue
//! #1588, entry 1): names match ignoring case, the stem sidecar is the raw's (else the first file by name), and only
//! its owner carries it. Temp folders only.

use std::path::{Path, PathBuf};

use lcc_catalog::{MediaKind, Op, Photo, PhotoId, Source};
use serde_json::json;

use crate::Session;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-owner-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn xmp(rating: u8) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:fixture="urn:example:owner" xmp:Rating="{rating}" fixture:Marker="theirs"/></rdf:RDF></x:xmpmeta>"#
    )
}

fn write_jpeg(path: &Path) {
    let img = lcc_raster::Rgba8::from_fn(40, 24, |x, y| [(x * 6) as u8, (y * 9) as u8, 7, 255]);
    let jpg =
        crate::export::encode_image(&img, &crate::export::ExportOptions { format: crate::export::ExportFormat::Jpeg, ..Default::default() }).unwrap();
    std::fs::write(path, jpg).unwrap();
}

/// The files under `d`, at any depth, by name.
fn names(d: &Path) -> Vec<String> {
    let mut v = Vec::new();
    let mut dirs = vec![d.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            if e.path().is_dir() {
                dirs.push(e.path());
            } else {
                v.push(e.file_name().to_string_lossy().into_owned());
            }
        }
    }
    v.sort();
    v
}

fn rating_of(s: &Session, name: &str) -> u8 {
    s.catalog.photos().find(|p| p.file_name == name).map(|p| p.rating).unwrap()
}

/// A card's `img_1.xmp` beside `IMG_1.png` (an app that writes lower case) goes with the photo on Import → Move and is
/// read; nothing is left on the card to be lost when it is formatted.
#[test]
fn move_takes_a_sidecar_spelled_in_another_case() {
    let base = temp_dir("case");
    let (card, dest) = (base.join("card"), base.join("Photos"));
    std::fs::create_dir_all(&card).unwrap();
    crate::tests_xmp::write_png(&card.join("IMG_1.png"), 1);
    std::fs::write(card.join("img_1.xmp"), xmp(4)).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [card.to_string_lossy()], "mode": "move", "destination": dest.to_string_lossy()})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    assert!(names(&card).is_empty(), "nothing is left on the card: {:?}", names(&card));
    let at_dest = names(&dest);
    assert!(at_dest.iter().any(|n| n.eq_ignore_ascii_case("IMG_1.xmp")), "{at_dest:?}");
    assert_eq!(rating_of(&s, "IMG_1.png"), 4, "the sidecar was read");
    let _ = std::fs::remove_dir_all(&base);
}

/// Two photos sharing a stem and its sidecar, moved with a `{seq}` rename: the sidecar goes with the one that owns it
/// (the first by name here; a raw when there is one), so the other never gets a copy of its packet, and the card's
/// copy goes once both have left.
#[test]
fn a_seq_rename_gives_the_shared_sidecar_to_one_photo() {
    let base = temp_dir("seq");
    let (card, dest) = (base.join("card"), base.join("Photos"));
    std::fs::create_dir_all(&card).unwrap();
    write_jpeg(&card.join("IMG_1.jpg"));
    crate::tests_xmp::write_png(&card.join("IMG_1.png"), 2);
    std::fs::write(card.join("IMG_1.xmp"), xmp(3)).unwrap();
    let mut s = Session::new().with_fs();
    let r = s
        .execute(
            "library.import",
            &json!({"paths": [card.to_string_lossy()], "mode": "move", "destination": dest.to_string_lossy(), "rename": "Trip-{seq:3}"}),
        )
        .unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(2), "{r}");
    let at_dest = names(&dest);
    let sidecars: Vec<&String> = at_dest.iter().filter(|n| n.ends_with(".xmp")).collect();
    assert_eq!(sidecars.len(), 1, "one photo carries it: {at_dest:?}");
    let jpg = s.catalog.photos().find(|p| p.kind != MediaKind::Raw && p.file_name.ends_with(".jpg")).unwrap();
    let stem = Path::new(&jpg.file_name).file_stem().unwrap().to_string_lossy().into_owned();
    assert_eq!(*sidecars[0], format!("{stem}.xmp"), "the JPEG owns it (first by name): {at_dest:?}");
    assert_eq!(jpg.rating, 3);
    let png = s.catalog.photos().find(|p| p.file_name.ends_with(".png")).unwrap();
    assert_eq!(png.rating, 0, "the PNG never took the JPEG's packet");
    assert!(names(&card).is_empty(), "{:?}", names(&card));
    let _ = std::fs::remove_dir_all(&base);
}

/// Read Metadata from File on the JPEG of a raw + JPEG pair never reads the raw's `IMG_1.xmp`, under either naming
/// preference; the raw does.
#[test]
fn reading_the_jpeg_of_a_pair_never_takes_the_raws_packet() {
    for naming in [crate::sidecar::SidecarNaming::Stem, crate::sidecar::SidecarNaming::Full] {
        let dir = temp_dir(&format!("pair-{naming:?}"));
        let raw = dir.join("IMG_1.CR3");
        let jpg = dir.join("IMG_1.JPG");
        std::fs::write(&raw, b"raw bytes; reading a sidecar doesn't decode").unwrap();
        write_jpeg(&jpg);
        std::fs::write(dir.join("IMG_1.xmp"), xmp(5)).unwrap();
        let mut s = Session::new().with_fs();
        s.xmp.naming = naming;
        for (id, path, kind) in [(1, &raw, MediaKind::Raw), (2, &jpg, MediaKind::Image)] {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let mut p = Photo::new(PhotoId(id), Source::File { path: path.to_string_lossy().into_owned() }, &name, "X", 4, 3, "");
            p.kind = kind;
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        s.selection = crate::Selection { ids: vec![PhotoId(1), PhotoId(2)], active: Some(PhotoId(1)) };
        let r = s.execute("photo.readMetadataFromFile", &json!({"ids": [1, 2]})).unwrap();
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().rating, 5, "{naming:?}: the raw reads its sidecar: {r}");
        assert_eq!(s.catalog.photo(PhotoId(2)).unwrap().rating, 0, "{naming:?}: the JPEG doesn't: {r}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// On a case-sensitive volume, `img_1.xmp` written by another app beside `IMG_1.png` is the photo's: a save merges
/// into it (its foreign property kept) instead of writing a second `IMG_1.xmp` that would hide it, and a read finds it.
#[test]
fn a_sidecar_spelled_in_another_case_is_saved_into_and_read() {
    crate::tests_xmp::skip_on_case_insensitive_volume!();
    let dir = temp_dir("save-case");
    crate::tests_xmp::write_png(&dir.join("IMG_1.png"), 3);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.to_string_lossy()]})).unwrap();
    std::fs::write(dir.join("img_1.xmp"), xmp(2)).unwrap();
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    s.execute("photo.saveMetadataToFile", &json!({})).unwrap();
    assert!(!dir.join("IMG_1.xmp").exists(), "{:?}", names(&dir));
    let theirs = std::fs::read_to_string(dir.join("img_1.xmp")).unwrap();
    assert!(theirs.contains("theirs") && theirs.contains("<xmp:Rating>4</xmp:Rating>"), "{theirs}");
    s.execute("photo.rate", &json!({"rating": 1})).unwrap();
    s.execute("photo.readMetadataFromFile", &json!({})).unwrap();
    assert_eq!(rating_of(&s, "IMG_1.png"), 4);
    let _ = std::fs::remove_dir_all(&dir);
}

/// On a case-sensitive volume holding `IMG_1.JPG` and `img_1.jpg`, Delete from Disk of the first leaves
/// `img_1.jpg.xmp`, the other photo's sidecar.
#[test]
fn delete_from_disk_leaves_the_sidecar_of_a_file_spelled_otherwise() {
    crate::tests_xmp::skip_on_case_insensitive_volume!();
    let dir = temp_dir("delete-case");
    write_jpeg(&dir.join("IMG_1.JPG"));
    write_jpeg(&dir.join("img_1.jpg"));
    std::fs::write(dir.join("img_1.jpg.xmp"), xmp(1)).unwrap();
    std::fs::write(dir.join("IMG_1.JPG.xmp"), xmp(2)).unwrap();
    let mut folders = crate::disk_delete::Folders::new(std::collections::HashSet::from([dir.join("IMG_1.JPG")]));
    assert_eq!(folders.sidecars_of(&dir.join("IMG_1.JPG")), vec![dir.join("IMG_1.JPG.xmp")]);
    let _ = std::fs::remove_dir_all(&dir);
}
