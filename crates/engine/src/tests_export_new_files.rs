//! FX-143: under Unique and Skip an export never replaces a file, also not one that appears in
//! the folder while it runs.

use serde_json::json;

use crate::Session;
use crate::export::{ExportFormat, ExportOptions};
use crate::tests_xmp::temp_dir;

fn jpeg() -> Vec<u8> {
    let pixels = [96u8; 12];
    let image = lcc_codecs::EncodeImage::new(2, 2, 3, lcc_codecs::Samples::U8(&pixels));
    lcc_codecs::encode_jpeg(&image, 90, lcc_codecs::ChromaSubsampling::S444, &Default::default()).unwrap()
}

/// FX-143: Unique and Skip never replace a file that appears after the export looked (another
/// export into the folder, a sync client). `exists` here writes "their" file right after it says
/// the name is free, as such a program would in the moment before the rename. Before, the export's
/// rename replaced it and reported success.
#[test]
fn unique_and_skip_never_replace_a_file_that_appears_meanwhile() {
    use crate::export::{Conflict, Destination, export_batch, write_file};
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    let dir = temp_dir("appears-meanwhile");
    let src = dir.join("src").join("IMG_7.jpg");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::write(&src, jpeg()).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    // `ext`: the one name that appears ("jpg": the file itself; "xmp": an Original's sidecar)
    let run = |s: &mut Session, conflict: Conflict, format: ExportFormat, ext: &str, tag: &str| {
        let out = dir.join(tag);
        let o = ExportOptions { conflict, format, ..Default::default() };
        let to = Destination::on_disk(out.to_string_lossy().into(), None);
        let planted: RefCell<Option<PathBuf>> = RefCell::new(None);
        let exists = |p: &str| {
            let path = Path::new(p);
            if planted.borrow().is_none() && path.extension().is_some_and(|x| x == ext) {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, b"theirs").unwrap();
                *planted.borrow_mut() = Some(path.to_path_buf());
                return false;
            }
            path.exists()
        };
        let files = export_batch(s, &[id], &o, &to, &mut write_file, &exists).unwrap();
        let theirs = planted.into_inner().expect("a file appeared");
        (files, theirs, out)
    };
    let names = |out: &Path| {
        let mut v: Vec<String> = std::fs::read_dir(out).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    };

    // Unique: the next free name; theirs kept
    let (files, theirs, out) = run(&mut s, Conflict::Unique, ExportFormat::Jpeg, "jpg", "unique");
    assert_eq!(std::fs::read(&theirs).unwrap(), b"theirs", "the file that appeared is kept");
    let ours = files[0]["path"].as_str().unwrap();
    assert!(ours.ends_with("IMG_7-2.jpg"), "{files:?}");
    assert!(std::fs::read(ours).unwrap().starts_with(&[0xff, 0xd8]), "ours is the export");
    assert_eq!(names(&out), ["IMG_7-2.jpg", "IMG_7.jpg"], "no temp file left");
    // Skip: skipped; theirs kept
    let (files, theirs, out) = run(&mut s, Conflict::Skip, ExportFormat::Jpeg, "jpg", "skip");
    assert_eq!(files[0]["skipped"].as_str(), Some(&*theirs.to_string_lossy()), "{files:?}");
    assert_eq!(std::fs::read(&theirs).unwrap(), b"theirs");
    assert_eq!(names(&out), ["IMG_7.jpg"]);
    // an Original's sidecar that appears: the photo moves to the next name with both its files,
    // and the copy it wrote under the first name is gone again
    let (files, theirs, out) = run(&mut s, Conflict::Unique, ExportFormat::Original, "xmp", "unique-sidecar");
    assert_eq!(std::fs::read(&theirs).unwrap(), b"theirs");
    assert!(files[0]["path"].as_str().unwrap().ends_with("IMG_7-2.jpg"), "{files:?}");
    assert_eq!(names(&out), ["IMG_7-2.jpg", "IMG_7-2.xmp", "IMG_7.xmp"]);
    let (files, _, out) = run(&mut s, Conflict::Skip, ExportFormat::Original, "xmp", "skip-sidecar");
    assert!(files[0]["skipped"].is_string(), "{files:?}");
    assert_eq!(names(&out), ["IMG_7.xmp"], "skipped with all its files");
    // Overwrite still replaces what it finds (the policy the user chose)
    let (files, theirs, _) = run(&mut s, Conflict::Overwrite, ExportFormat::Jpeg, "jpg", "overwrite");
    assert_eq!(files[0]["path"].as_str(), Some(&*theirs.to_string_lossy()));
    assert!(std::fs::read(&theirs).unwrap().starts_with(&[0xff, 0xd8]));
}

/// FX-143: a movie placed as a new file never replaces one that is there; it stays in its temp
/// file to be placed elsewhere.
#[test]
fn a_movie_placed_as_a_new_file_never_replaces_one() {
    use crate::export_video::TempFile;
    let dir = temp_dir("movie-new");
    let theirs = dir.join("clip.mp4");
    std::fs::write(&theirs, b"theirs").unwrap();
    let tmp = dir.join("render.tmp");
    std::fs::write(&tmp, b"ours").unwrap();
    let movie = TempFile(tmp.clone());
    assert_eq!(movie.move_new_to(&theirs.to_string_lossy(), &|| false), Ok(false));
    assert_eq!(std::fs::read(&theirs).unwrap(), b"theirs");
    let free = dir.join("sub").join("clip-2.mp4");
    assert_eq!(movie.move_new_to(&free.to_string_lossy(), &|| false), Ok(true));
    assert_eq!(std::fs::read(&free).unwrap(), b"ours");
    assert!(!tmp.exists(), "moved, not copied");
}

fn names(dir: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

/// A large file's copy stops between chunks when told to, and refuses a source that is not the length it had when the
/// export was prepared (another program is writing it): the earlier file at the name stays, and nothing else is left.
#[test]
fn a_file_copy_stops_when_cancelled_and_refuses_a_source_that_changed() {
    use crate::export::{CANCELLED, copy_file};
    use std::cell::Cell;
    let dir = temp_dir("copy-stops");
    let src = dir.join("big.bin");
    let len = 20u64 << 20;
    std::fs::File::create(&src).unwrap().set_len(len).unwrap();
    let dest = dir.join("copy.bin");
    std::fs::write(&dest, b"earlier").unwrap();
    let to = dest.to_string_lossy().into_owned();
    // cancelled after the first chunk
    let asked = Cell::new(0);
    let stop = || {
        asked.set(asked.get() + 1);
        asked.get() > 1
    };
    assert_eq!(copy_file(&src, len, &to, false, &stop), Err(CANCELLED.to_string()));
    assert_eq!(asked.get(), 2, "asked before each chunk, and no more once told to stop");
    // one byte more than expected (it grew), one byte less (it got shorter)
    for (expected, why) in [(len - 1, "grew"), (len + 1, "got shorter")] {
        let e = copy_file(&src, expected, &to, false, &|| false).unwrap_err();
        assert!(e.contains(why) && e.contains("big.bin") && e.contains("copy.bin"), "{e}");
        let said = crate::said::recall(&e).expect("the copy's error keeps its template");
        assert_eq!(said.values[0], ("name", to.clone()));
        assert!(crate::said::recall(&said.values[1].1).is_some(), "and so does its reason: {e}");
    }
    assert_eq!(std::fs::read(&dest).unwrap(), b"earlier");
    assert_eq!(names(&dir), ["big.bin", "copy.bin"], "no temp file left");
    // the length it has: copied
    assert_eq!(copy_file(&src, len, &to, false, &|| false), Ok(true));
    assert_eq!(std::fs::metadata(&dest).unwrap().len(), len);
    // and an empty file
    let empty = dir.join("empty.bin");
    std::fs::write(&empty, b"").unwrap();
    assert_eq!(copy_file(&empty, 0, &dir.join("sub").join("empty.bin").to_string_lossy(), true, &|| false), Ok(true));
}

/// A large file's copy behaves as the byte writers do: a `.partial` file of the user's stays, a new-file copy never
/// replaces, a link at the name is written through, the replaced file keeps its permissions, and the source's are not
/// copied.
#[test]
fn a_file_copy_is_written_as_any_exported_file_is() {
    use crate::export::copy_file;
    let dir = temp_dir("copy-writes");
    let src = dir.join("original.mov");
    std::fs::write(&src, b"the original").unwrap();
    let dest = dir.join("copy.mov");
    std::fs::write(&dest, b"earlier").unwrap();
    std::fs::write(dir.join("copy.mov.partial"), b"the user's").unwrap();
    let to = dest.to_string_lossy().into_owned();
    assert_eq!(copy_file(&src, 12, &to, true, &|| false), Ok(false), "a new file only");
    assert_eq!(std::fs::read(&dest).unwrap(), b"earlier");
    assert_eq!(copy_file(&src, 12, &to, false, &|| false), Ok(true));
    assert_eq!(std::fs::read(&dest).unwrap(), b"the original");
    assert_eq!(std::fs::read(dir.join("copy.mov.partial")).unwrap(), b"the user's");
    assert_eq!(names(&dir), ["copy.mov", "copy.mov.partial", "original.mov"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o400)).unwrap();
        let fresh = dir.join("fresh.mov");
        assert_eq!(copy_file(&src, 12, &fresh.to_string_lossy(), true, &|| false), Ok(true));
        assert_eq!(mode(&fresh) & 0o200, 0o200, "a read-only original does not give a read-only export");
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o640)).unwrap();
        let link = dir.join("link.mov");
        std::os::unix::fs::symlink(&dest, &link).unwrap();
        assert_eq!(copy_file(&src, 12, &link.to_string_lossy(), false, &|| false), Ok(true));
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "written through the link");
        assert_eq!(mode(&dest), 0o640);
    }
}

/// A cancel while a large Original is being copied ends the batch as cancelled, with nothing written and no error.
#[test]
fn a_cancel_during_a_large_copy_ends_the_batch_and_writes_nothing() {
    use crate::export::{BatchStop, Conflict, Destination, TakenNames, prepare_batch, run_batch_sharing, write_file};
    let dir = temp_dir("copy-cancel");
    let src = dir.join("src").join("IMG_7.jpg");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::write(&src, jpeg()).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    // (past the size an Original is copied file to file from, sparse)
    std::fs::OpenOptions::new().write(true).open(&src).unwrap().set_len(40 << 20).unwrap();
    for conflict in [Conflict::Unique, Conflict::Overwrite] {
        let o = ExportOptions { format: ExportFormat::Original, conflict, ..Default::default() };
        let items = prepare_batch(&mut s, &[id], &o).unwrap();
        let out = dir.join(format!("{conflict:?}"));
        let to = Destination::on_disk(out.to_string_lossy().into(), None);
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        // (asked for the name right before the copy: the cancel arrives when the file is about to be written)
        let exists = |p: &str| {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            std::path::Path::new(p).exists()
        };
        let done =
            run_batch_sharing(items, &o, &to, &mut write_file, &exists, true, &mut |_, _| true, Some(cancel.clone()), &mut TakenNames::default());
        assert_eq!(done.stopped, Some(BatchStop::Cancelled), "{conflict:?}: {:?}", done.files);
        assert!(done.files.is_empty(), "{conflict:?}: {:?}", done.files);
        assert!(!out.exists() || names(&out).is_empty(), "{conflict:?}: {:?}", names(&out));
    }
}

/// An export to a path ending in `.xmp` that has a sidecar would write both to one file: refused, nothing written.
#[test]
fn a_sidecar_is_never_written_over_its_own_file() {
    use crate::export::{Destination, export_batch, export_photo, write_file};
    let dir = temp_dir("sidecar-is-main");
    let src = dir.join("IMG_7.jpg");
    std::fs::write(&src, jpeg()).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let o = ExportOptions { format: ExportFormat::Original, ..Default::default() };
    for name in ["copy.xmp", "copy.XMP"] {
        let target = dir.join("out").join(name);
        let e = export_photo(&mut s, id, &o, 1).unwrap();
        let err = e.save(&target.to_string_lossy(), &s.original_guard()).unwrap_err();
        assert!(err.contains("doesn't end in .xmp"), "{err}");
        let to = Destination::on_disk(String::new(), Some(target.to_string_lossy().into()));
        let err = export_batch(&mut s, &[id], &o, &to, &mut write_file, &|p| std::path::Path::new(p).exists()).unwrap_err();
        assert!(err.contains("doesn't end in .xmp"), "{err}");
        assert!(!target.exists(), "{name}");
    }
}

/// The names tried when files keep appearing under them are limited: the hundredth is still used, one more is not tried.
#[test]
fn new_names_are_tried_a_limited_number_of_times() {
    use crate::export::{Destination, export_batch, write_file, write_file_new};
    use std::sync::atomic::{AtomicUsize, Ordering};
    static LAST_WINS: AtomicUsize = AtomicUsize::new(0);
    static NEVER: AtomicUsize = AtomicUsize::new(0);
    fn hundredth(p: &str, b: &[u8]) -> Result<bool, String> {
        if LAST_WINS.fetch_add(1, Ordering::Relaxed) < 99 { Ok(false) } else { write_file_new(p, b) }
    }
    fn never(_: &str, _: &[u8]) -> Result<bool, String> {
        NEVER.fetch_add(1, Ordering::Relaxed);
        Ok(false)
    }
    let dir = temp_dir("new-name-tries");
    let src = dir.join("IMG_7.jpg");
    std::fs::write(&src, jpeg()).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let mut run = |write_new: crate::export::NewFileWrite, out: &str| {
        let to = Destination { dir: dir.join(out).to_string_lossy().into(), write_new: Some(write_new), ..Default::default() };
        export_batch(&mut s, &[id], &ExportOptions::default(), &to, &mut write_file, &|p| std::path::Path::new(p).exists())
    };
    let done = run(hundredth, "a").unwrap();
    assert!(done[0]["path"].is_string(), "{done:?}");
    let err = run(never, "b").unwrap_err();
    assert!(err.contains("other files kept appearing"), "{err}");
    assert_eq!(NEVER.load(Ordering::Relaxed), 100);
}

/// A file the export created and then cannot remove again (its sidecar failed, or a file appeared under the sidecar's
/// name) is named in the error and listed as `kept`, and no other name is tried.
#[cfg(unix)]
#[test]
fn a_new_file_that_cannot_be_removed_again_is_reported() {
    use crate::export::{Destination, export_batch_outcome, write_file, write_file_new};
    use std::os::unix::fs::PermissionsExt;
    fn lock(sidecar: &str) {
        std::fs::set_permissions(std::path::Path::new(sidecar).parent().unwrap(), std::fs::Permissions::from_mode(0o500)).unwrap();
    }
    fn failing(p: &str, b: &[u8]) -> Result<bool, String> {
        if p.ends_with(".xmp") {
            lock(p);
            return Err(format!("{p}: disk full"));
        }
        write_file_new(p, b)
    }
    fn taken(p: &str, b: &[u8]) -> Result<bool, String> {
        if p.ends_with(".xmp") {
            lock(p);
            return Ok(false);
        }
        write_file_new(p, b)
    }
    let dir = temp_dir("remove-own");
    let src = dir.join("IMG_7.jpg");
    std::fs::write(&src, jpeg()).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    let o = ExportOptions { format: ExportFormat::Original, ..Default::default() };
    for (write_new, why, tag) in [(failing as crate::export::NewFileWrite, "disk full", "a"), (taken, "a file appeared", "b")] {
        let out = dir.join(tag);
        let to = Destination { dir: out.to_string_lossy().into(), write_new: Some(write_new), ..Default::default() };
        let done = export_batch_outcome(&mut s, &[id], &o, &to, &mut write_file, &|p| std::path::Path::new(p).exists()).unwrap();
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o700)).unwrap();
        let entry = &done.files[0];
        // (a user who may write anywhere removes it all the same: nothing to report then)
        if names(&out).is_empty() {
            continue;
        }
        let err = entry["error"].as_str().unwrap_or_else(|| panic!("{entry}"));
        assert!(err.contains(why) && err.contains("not removed") && err.contains("IMG_7.jpg"), "{err}");
        assert_eq!(entry["kept"].as_array().map(Vec::len), Some(1), "{entry}");
        assert_eq!(names(&out), ["IMG_7.jpg"], "no other name was tried");
    }
}

/// The same for a large Original, which is copied file to file rather than written from memory (#1662): a file that
/// appears at the destination after the export looked is kept.
#[test]
fn a_large_copy_never_replaces_a_file_that_appears_meanwhile() {
    use crate::export::{Conflict, Destination, export_batch, write_file};
    use std::cell::Cell;
    let dir = temp_dir("large-appears-meanwhile");
    let src = dir.join("src").join("IMG_7.jpg");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::write(&src, jpeg()).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    // (past the size an Original is copied file to file from, sparse)
    let len = 40u64 << 20;
    std::fs::OpenOptions::new().write(true).open(&src).unwrap().set_len(len).unwrap();
    for conflict in [Conflict::Unique, Conflict::Skip] {
        let out = dir.join(format!("{conflict:?}"));
        let o = ExportOptions { conflict, format: ExportFormat::Original, ..Default::default() };
        let to = Destination::on_disk(out.to_string_lossy().into(), None);
        let planted = Cell::new(false);
        let exists = |p: &str| {
            let path = std::path::Path::new(p);
            if !planted.get() && path.extension().is_some_and(|x| x == "jpg") {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, b"theirs").unwrap();
                planted.set(true);
                return false;
            }
            path.exists()
        };
        let files = export_batch(&mut s, &[id], &o, &to, &mut write_file, &exists).unwrap();
        assert!(planted.get(), "{conflict:?}: a file appeared");
        assert_eq!(std::fs::read(out.join("IMG_7.jpg")).unwrap(), b"theirs", "{conflict:?}: the file that appeared is kept");
        if conflict == Conflict::Skip {
            assert!(files[0]["skipped"].is_string(), "{files:?}");
            assert_eq!(names(&out), ["IMG_7.jpg"]);
        } else {
            assert!(files[0]["path"].as_str().is_some_and(|p| p.ends_with("IMG_7-2.jpg")), "{files:?}");
            assert_eq!(std::fs::metadata(out.join("IMG_7-2.jpg")).unwrap().len(), len, "ours is the whole file");
            assert_eq!(names(&out), ["IMG_7-2.jpg", "IMG_7-2.xmp", "IMG_7.jpg"], "no temp file left");
        }
    }
}
