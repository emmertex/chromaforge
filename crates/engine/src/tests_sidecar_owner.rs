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

const NAMINGS: [crate::sidecar::SidecarNaming; 2] = [crate::sidecar::SidecarNaming::Stem, crate::sidecar::SidecarNaming::Full];

/// A folder with a raw the library is not given, the JPEG beside it and the raw's `IMG_1.xmp`.
fn pair_folder(tag: &str) -> (PathBuf, PathBuf) {
    let dir = temp_dir(tag);
    let jpg = dir.join("IMG_1.JPG");
    std::fs::write(dir.join("IMG_1.CR3"), b"never imported").unwrap();
    write_jpeg(&jpg);
    std::fs::write(dir.join("IMG_1.xmp"), xmp(2)).unwrap();
    (dir, jpg)
}

/// A raw the library never took in still owns the pair's `IMG_1.xmp`, as rename and Delete from Disk have it: the JPEG
/// imported alone neither reads it nor writes into it, under either naming and whichever thread writes.
#[test]
fn a_jpeg_imported_without_its_raw_leaves_the_raws_sidecar_alone() {
    for naming in NAMINGS {
        for background in [false, true] {
            let (dir, jpg) = pair_folder(&format!("lone-jpeg-{naming:?}-{background}"));
            let mut s = Session::new().with_fs();
            s.xmp.naming = naming;
            s.execute("library.import", &json!({"paths": [jpg.to_string_lossy()]})).unwrap();
            assert_eq!(rating_of(&s, "IMG_1.JPG"), 0, "{naming:?}: the raw's rating is not taken");
            s.xmp.auto_write = true;
            s.set_background_sidecar_writes(background);
            s.execute("photo.rate", &json!({"rating": 4})).unwrap();
            s.flush_sidecar_writes();
            assert_eq!(std::fs::read_to_string(dir.join("IMG_1.xmp")).unwrap(), xmp(2), "{naming:?} {background}");
            let own = std::fs::read_to_string(dir.join("IMG_1.JPG.xmp")).unwrap();
            assert!(own.contains("<xmp:Rating>4</xmp:Rating>"), "{naming:?} {background}: {own}");
            s.xmp.auto_write = false;
            s.execute("photo.rate", &json!({"rating": 1})).unwrap();
            s.execute("photo.saveMetadataToFile", &json!({})).unwrap();
            s.execute("photo.rate", &json!({"rating": 3})).unwrap();
            s.execute("photo.readMetadataFromFile", &json!({})).unwrap();
            assert_eq!(rating_of(&s, "IMG_1.JPG"), 1, "{naming:?} {background}: it reads its own");
            assert_eq!(std::fs::read_to_string(dir.join("IMG_1.xmp")).unwrap(), xmp(2), "{naming:?} {background}: saved");
            drop(s);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// A photo never in step with a sidecar: the first automatic write looks at its own, not at the raw's (which would read
/// as a conflict).
#[test]
fn a_first_automatic_write_looks_past_the_raws_sidecar() {
    for background in [false, true] {
        let (dir, jpg) = pair_folder(&format!("lone-first-{background}"));
        let mut s = Session::new().with_fs();
        let mut p = Photo::new(PhotoId(1), Source::File { path: jpg.to_string_lossy().into_owned() }, "IMG_1.JPG", "JPEG", 40, 24, "");
        p.kind = MediaKind::Image;
        // (read: an unread original gets no automatic write)
        p.content_hash = Some("read".into());
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        s.selection = crate::Selection::single(PhotoId(1));
        s.xmp.auto_write = true;
        s.set_background_sidecar_writes(background);
        s.execute("photo.rate", &json!({"rating": 4})).unwrap();
        s.flush_sidecar_writes();
        assert_eq!(std::fs::read_to_string(dir.join("IMG_1.xmp")).unwrap(), xmp(2), "{background}");
        let own = std::fs::read_to_string(dir.join("IMG_1.JPG.xmp"))
            .unwrap_or_else(|e| panic!("{background}: {e}: {:?} {:?}", names(&dir), s.catalog.photo(PhotoId(1))));
        assert!(own.contains("<xmp:Rating>4</xmp:Rating>"), "{background}: {own}");
        assert!(!s.catalog.photo(PhotoId(1)).unwrap().xmp.is_some_and(|x| x.disagrees), "{background}");
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A raw copied in beside a JPEG that had `IMG_1.xmp` to itself takes it: the JPEG shows its file as changed, and its
/// next write goes to `IMG_1.JPG.xmp`.
#[test]
fn a_raw_arriving_beside_a_jpeg_takes_the_stem_sidecar() {
    let dir = temp_dir("raw-arrives");
    let jpg = dir.join("IMG_1.JPG");
    write_jpeg(&jpg);
    std::fs::write(dir.join("IMG_1.xmp"), xmp(2)).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [jpg.to_string_lossy()]})).unwrap();
    assert_eq!(rating_of(&s, "IMG_1.JPG"), 2, "alone, it owns the stem sidecar");
    let id = s.catalog.photos().next().unwrap().id;
    std::fs::write(dir.join("IMG_1.CR3"), b"copied in later").unwrap();
    crate::sidecar_owner::forget_listings();
    assert_eq!(s.xmp_status(id), lcc_catalog::XmpStatus::ChangedOnDisk);
    s.xmp.auto_write = true;
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    assert_eq!(std::fs::read_to_string(dir.join("IMG_1.xmp")).unwrap(), xmp(2));
    assert!(std::fs::read_to_string(dir.join("IMG_1.JPG.xmp")).unwrap().contains("<xmp:Rating>4</xmp:Rating>"));
    assert_eq!(s.xmp_status(id), lcc_catalog::XmpStatus::InSync);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Renaming the JPEG does not take a copy of the raw's `IMG_1.xmp` to its new name, where it would be its own.
#[test]
fn renaming_a_jpeg_beside_a_raw_leaves_the_raws_sidecar() {
    for naming in NAMINGS {
        let (dir, jpg) = pair_folder(&format!("lone-rename-{naming:?}"));
        let mut s = Session::new().with_fs();
        s.xmp.naming = naming;
        s.execute("library.import", &json!({"paths": [jpg.to_string_lossy()]})).unwrap();
        s.execute("photo.rate", &json!({"rating": 4})).unwrap();
        s.execute("photo.saveMetadataToFile", &json!({})).unwrap();
        s.execute("photo.rename", &json!({"template": "Trip"})).unwrap();
        let after = names(&dir);
        assert_eq!(after, ["IMG_1.CR3", "IMG_1.xmp", "Trip.JPG", "Trip.JPG.xmp"], "{naming:?}");
        assert_eq!(std::fs::read_to_string(dir.join("IMG_1.xmp")).unwrap(), xmp(2), "{naming:?}");
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// An old `<file>.xmp` that becomes the JPEG's sidecar when a raw arrives is not read over the library unasked; one
/// saved since, or within the same second, is.
#[test]
fn an_old_sidecar_that_takes_the_stem_ones_place_is_not_read_automatically() {
    for (offset, read) in [(-3600_i64, false), (-1, false), (0, true), (3600, true)] {
        let dir = temp_dir(&format!("leftover{offset}"));
        let jpg = dir.join("IMG_1.JPG");
        write_jpeg(&jpg);
        std::fs::write(dir.join("IMG_1.xmp"), xmp(2)).unwrap();
        let own = dir.join("IMG_1.JPG.xmp");
        // (a size of its own, so a sidecar of the same second still shows as changed)
        std::fs::write(&own, format!("{}\n", xmp(5))).unwrap();
        let second = std::time::Duration::from_secs(1_700_000_000);
        let set = |p: &Path, offset: i64| {
            let time = std::time::UNIX_EPOCH + second + std::time::Duration::from_secs((3600 + offset) as u64);
            std::fs::File::options().write(true).open(p).unwrap().set_modified(time).unwrap();
        };
        set(&dir.join("IMG_1.xmp"), 0);
        set(&own, offset);
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [jpg.to_string_lossy()]})).unwrap();
        let id = s.catalog.photos().next().unwrap().id;
        assert_eq!(rating_of(&s, "IMG_1.JPG"), 2);
        std::fs::write(dir.join("IMG_1.CR3"), b"copied in later").unwrap();
        crate::sidecar_owner::forget_listings();
        s.execute("photo.autoReadMetadata", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(rating_of(&s, "IMG_1.JPG"), if read { 5 } else { 2 }, "{offset}");
        // one held back is marked for the person to settle, as Synchronize says it is
        assert_eq!(s.xmp_status(id) == lcc_catalog::XmpStatus::Conflict, !read, "{offset}");
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// On a case-sensitive volume, the JPEG's own sidecar spelled in another case is found past the raw's stem one.
#[test]
fn a_jpegs_own_sidecar_in_another_case_is_found_past_the_raws() {
    crate::tests_xmp::skip_on_case_insensitive_volume!();
    let (dir, jpg) = pair_folder("lone-case");
    std::fs::rename(dir.join("IMG_1.xmp"), dir.join("img_1.xmp")).unwrap();
    std::fs::write(dir.join("img_1.jpg.xmp"), xmp(3)).unwrap();
    let found = crate::sidecar::find_sidecar(&jpg.to_string_lossy(), crate::sidecar::SidecarNaming::Stem);
    assert_eq!(found, Some(dir.join("img_1.jpg.xmp")));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Renaming a raw and its JPEG together, in either order, sends the raw's `IMG_1.xmp` with the raw, and undoing it
/// puts every file back.
#[test]
fn a_batch_rename_keeps_the_stem_sidecar_with_the_raw() {
    for (raw_to, jpg_to) in [("Trip-1.CR3", "Trip-2.JPG"), ("Trip.CR3", "Trip.JPG")] {
        for raw_first in [true, false] {
            let dir = temp_dir(&format!("batch-{raw_to}-{raw_first}"));
            let at = |n: &str| dir.join(n).to_string_lossy().into_owned();
            for (name, body) in [("IMG_1.CR3", "raw"), ("IMG_1.JPG", "jpg"), ("IMG_1.xmp", "raw's"), ("IMG_1.JPG.xmp", "jpg's")] {
                std::fs::write(dir.join(name), body).unwrap();
            }
            let mut moves = vec![(at("IMG_1.CR3"), at(raw_to)), (at("IMG_1.JPG"), at(jpg_to))];
            if !raw_first {
                moves.reverse();
            }
            let what = format!("{raw_to} {jpg_to} raw first: {raw_first}");
            crate::rename::move_all(&crate::rename::RealFs, &moves).unwrap();
            let raw_xmp = Path::new(raw_to).with_extension("xmp").to_string_lossy().into_owned();
            let mut want = vec![raw_to.to_string(), raw_xmp.clone(), jpg_to.to_string(), format!("{jpg_to}.xmp")];
            want.sort();
            let mut got = names(&dir);
            got.sort();
            assert_eq!(got, want, "{what}");
            assert_eq!(std::fs::read_to_string(dir.join(&raw_xmp)).unwrap(), "raw's", "{what}");
            assert_eq!(std::fs::read_to_string(dir.join(format!("{jpg_to}.xmp"))).unwrap(), "jpg's", "{what}");

            let back: Vec<(String, String)> = moves.iter().rev().map(|(a, b)| (b.clone(), a.clone())).collect();
            crate::rename::move_all(&crate::rename::RealFs, &back).unwrap();
            let mut got = names(&dir);
            got.sort();
            assert_eq!(got, ["IMG_1.CR3", "IMG_1.JPG", "IMG_1.JPG.xmp", "IMG_1.xmp"], "{what}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// Without a raw beside it, or a raw itself (a DNG beside the file it was converted from), a file of a pair reads the
/// stem sidecar as before under Stem naming, and not under Full naming when another file owns it.
#[test]
fn a_pair_without_a_raw_to_hold_it_off_reads_as_before() {
    use crate::sidecar::{SidecarNaming, find_sidecar};
    for (owner, other) in [("IMG_1.jpg", "IMG_1.png"), ("IMG_1.CR3", "IMG_1.dng")] {
        let dir = temp_dir(&format!("noraw-{other}"));
        for name in [owner, other, "IMG_1.xmp"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let path = dir.join(other).to_string_lossy().into_owned();
        assert_eq!(find_sidecar(&path, SidecarNaming::Stem), Some(dir.join("IMG_1.xmp")), "{other}");
        assert_eq!(find_sidecar(&path, SidecarNaming::Full), None, "{other}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A lone sidecar of another name put in place with an older date, no raw beside it, is read as any change is.
#[test]
fn a_lone_older_sidecar_is_still_read_automatically() {
    let dir = temp_dir("lone-older");
    let jpg = dir.join("IMG_1.JPG");
    write_jpeg(&jpg);
    let stem = dir.join("IMG_1.xmp");
    std::fs::write(&stem, xmp(2)).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [jpg.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let own = dir.join("IMG_1.JPG.xmp");
    std::fs::write(&own, format!("{}\n", xmp(5))).unwrap();
    let time = std::fs::metadata(&stem).unwrap().modified().unwrap() - std::time::Duration::from_secs(3600);
    std::fs::File::options().write(true).open(&own).unwrap().set_modified(time).unwrap();
    std::fs::remove_file(&stem).unwrap();
    s.execute("photo.autoReadMetadata", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(rating_of(&s, "IMG_1.JPG"), 5);
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}
