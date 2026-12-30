//! Import → Move: files (and their sidecars) end up at the destination, and a source is removed
//! only when its move fully succeeded. Temp dirs only.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::Session;
use crate::import_move::{Fault, inject};

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-move-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write_png(path: &Path, seed: u8) {
    let (w, h) = (40usize, 24usize);
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 5) as u8, (i / w * 7) as u8, seed, 255]).collect();
    let img = lcc_raster::Rgba8 { width: w, height: h, data };
    let bytes = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
    // undated files take the file's date: noon UTC, 14 January in every zone the tests run in
    let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_768_392_000);
    std::fs::File::options().write(true).open(path).unwrap().set_modified(t).unwrap();
}

fn xmp(rating: u8) -> String {
    format!(
        r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="{rating}"/></rdf:RDF></x:xmpmeta>"#
    )
}

fn session() -> Session {
    let mut s = Session::new().with_fs();
    // undated files are filed by the import time
    s.clock = Box::new(|| "2026-01-14T05:58:48".to_string());
    s
}

fn import_move(s: &mut Session, paths: &[&Path], dest: &Path, extra: Value) -> Value {
    let mut p =
        json!({"paths": paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(), "mode": "move", "destination": dest.to_string_lossy()});
    if let (Some(o), Some(e)) = (p.as_object_mut(), extra.as_object()) {
        o.extend(e.clone());
    }
    s.execute("library.import", &p).unwrap()
}

fn len(v: &Value, key: &str) -> usize {
    v[key].as_array().map(Vec::len).unwrap_or(0)
}

fn photo_paths(s: &Session) -> Vec<String> {
    let mut v: Vec<String> = s
        .catalog
        .photos()
        .filter_map(|p| match &p.source {
            lcc_catalog::Source::File { path } => Some(path.clone()),
            _ => None,
        })
        .collect();
    v.sort();
    v
}

fn files_under(d: &Path) -> Vec<String> {
    fn walk(d: &Path, base: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, base, out);
            } else {
                out.push(p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut out = Vec::new();
    walk(d, d, &mut out);
    out.sort();
    out
}

/// Same volume: renamed into the folder template, sidecars (both namings) along, sources gone,
/// the catalog points at the new files; undo forgets the photos but leaves the files.
#[test]
fn move_into_a_folder_template_with_sidecars() {
    let base = temp_dir("same");
    let (card, dest) = (base.join("card"), base.join("Photos"));
    write_png(&card.join("a.png"), 1);
    std::fs::write(card.join("a.xmp"), xmp(3)).unwrap();
    write_png(&card.join("b.png"), 2);
    std::fs::write(card.join("b.png.xmp"), xmp(4)).unwrap();
    let a_bytes = std::fs::read(card.join("a.png")).unwrap();
    let mut s = session();
    let r = import_move(&mut s, &[&card], &dest, json!({"organize": "{date:%Y}/{date:%Y%m%d}", "rename": "{date:%Y%m%d}_{seq:3}"}));
    assert_eq!(len(&r, "imported"), 2, "{r}");
    assert_eq!(len(&r, "moved"), 2, "{r}");
    assert_eq!(len(&r, "kept"), 0, "{r}");
    assert_eq!(
        files_under(&dest),
        ["2026/20260114/20260114_001.png", "2026/20260114/20260114_001.xmp", "2026/20260114/20260114_002.png", "2026/20260114/20260114_002.png.xmp"]
    );
    assert_eq!(files_under(&card), Vec::<String>::new(), "the card is empty");
    assert_eq!(std::fs::read(dest.join("2026/20260114/20260114_001.png")).unwrap(), a_bytes);
    let day = dest.join("2026").join("20260114");
    assert_eq!(photo_paths(&s), [day.join("20260114_001.png").to_string_lossy(), day.join("20260114_002.png").to_string_lossy()]);
    let mut ratings: Vec<u8> = s.catalog.photos().map(|p| p.rating).collect();
    ratings.sort();
    assert_eq!(ratings, [3, 4], "the sidecars were read");
    assert_eq!(r["moved"][0]["sidecars"][0], day.join("20260114_001.xmp").to_string_lossy().as_ref());
    // undo: the photos leave the library, the moved files stay where they are now
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.len(), 0);
    assert_eq!(files_under(&dest).len(), 4);
    let _ = std::fs::remove_dir_all(&base);
}

/// Another volume (no hard links): copied, verified and only then the source removed.
#[test]
fn move_across_volumes_copies_then_removes() {
    let base = temp_dir("xvol");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("a.png"), 1);
    std::fs::write(card.join("a.xmp"), xmp(2)).unwrap();
    let bytes = std::fs::read(card.join("a.png")).unwrap();
    let mut s = session();
    inject(Fault::NoLink);
    let r = import_move(&mut s, &[&card], &dest, json!({"organize": "flat"}));
    inject(Fault::None);
    assert_eq!(len(&r, "moved"), 1, "{r}");
    assert_eq!(files_under(&dest), ["a.png", "a.xmp"]);
    assert_eq!(std::fs::read(dest.join("a.png")).unwrap(), bytes);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(std::fs::metadata(dest.join("a.png")).unwrap().nlink(), 1, "a real copy, not a link");
    }
    assert!(!card.join("a.png").exists() && !card.join("a.xmp").exists());
    let _ = std::fs::remove_dir_all(&base);
}

/// Hands out at most 8 KiB per read, as `io::copy` reads a file.
struct Trickle<'a>(&'a [u8]);

impl std::io::Read for Trickle<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(8192).min(self.0.len());
        buf[..n].copy_from_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        Ok(n)
    }
}

/// Keeps what is written and counts the writes.
#[derive(Default)]
struct CountedWrites {
    data: Vec<u8>,
    writes: usize,
}

impl std::io::Write for CountedWrites {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.writes += 1;
        self.data.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Copies to another volume reach it in 1 MiB writes, not one per 8 KiB read: on a network share
/// every write waits for the server (upstream issue #3561).
#[test]
fn copies_are_written_in_large_chunks() {
    use crate::import_move::{COPY_CHUNK, copy_in_chunks};
    for len in [0, 1, COPY_CHUNK - 1, COPY_CHUNK, COPY_CHUNK + 1, 3 * COPY_CHUNK + 12_345] {
        let src: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
        let mut out = CountedWrites::default();
        let n = copy_in_chunks(&mut Trickle(&src), &mut out).unwrap();
        assert_eq!(n, len as u64);
        assert!(out.data == src, "{len} bytes: the copy differs");
        assert_eq!(out.writes, len.div_ceil(COPY_CHUNK), "{len} bytes");
    }
}

/// The one chunked copy can be told to stop: `before` is asked ahead of every chunk (the first too) with the bytes copied
/// so far, and its error ends the copy as it is, with only the chunks before it written. An export's large Original
/// copy ([`crate::export::copy_file`]) is this copy, so it is counted for the thread's I/O job as every other copy is.
#[test]
fn the_chunked_copy_asks_before_each_chunk_and_an_export_copy_is_counted() {
    use crate::import_move::{COPY_CHUNK, copy_in_chunks_checked};
    let src: Vec<u8> = (0..3 * COPY_CHUNK + 7).map(|i| (i % 251) as u8).collect();
    let mut asked = Vec::new();
    let mut out = CountedWrites::default();
    let n = copy_in_chunks_checked(&mut Trickle(&src), &mut out, &mut |copied| {
        asked.push(copied);
        Ok(())
    })
    .unwrap();
    let chunk = COPY_CHUNK as u64;
    assert_eq!((n, asked), (src.len() as u64, vec![0, chunk, 2 * chunk, 3 * chunk, 3 * chunk + 7]));
    // stopped by the check before the third chunk: two chunks are written, and the error is the check's own
    let mut out = CountedWrites::default();
    let err = copy_in_chunks_checked(&mut Trickle(&src), &mut out, &mut |copied| {
        if copied >= 2 * chunk { Err(std::io::Error::other("stop here")) } else { Ok(()) }
    })
    .unwrap_err();
    assert_eq!((err.to_string().as_str(), out.data.len()), ("stop here", 2 * COPY_CHUNK));
    // an export's copy of a large file is counted for the job, written on its destination and read on its source
    let base = temp_dir("export-copy-counted");
    let (from, to) = (base.join("big.bin"), base.join("out").join("copy.bin"));
    std::fs::write(&from, &src).unwrap();
    let job = io_job();
    let copied =
        crate::memory::with_job(Some(job.clone()), || crate::export::copy_file(&from, src.len() as u64, &to.to_string_lossy(), true, &|| false));
    assert_eq!(copied, Ok(true));
    let m = job.moved();
    assert_eq!((m.read, m.written), (src.len() as u64, src.len() as u64));
    assert_eq!(std::fs::read(&to).unwrap(), src);
    std::fs::remove_dir_all(&base).unwrap();
}

/// A job state for the thread, on a fake clock.
fn io_job() -> std::sync::Arc<crate::io_sched::JobState> {
    let clock: std::sync::Arc<dyn crate::io_sched::clock::Clock> = std::sync::Arc::new(crate::io_sched::clock::FakeClock::default());
    let key = lcc_catalog::folders::volume_key("/a", &lcc_catalog::folders::Mounts::none());
    std::sync::Arc::new(crate::io_sched::JobState::new(1, key, clock, std::sync::Weak::new()))
}

/// A reader and a writer that note the side the thread's job says it is on at each call.
struct Noting<'a, T> {
    inner: T,
    job: &'a crate::io_sched::JobState,
    seen: &'a std::sync::Mutex<Vec<Option<crate::io_sched::job::Side>>>,
}

impl<T: std::io::Read> std::io::Read for Noting<'_, T> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.seen.lock().unwrap().push(self.job.on());
        self.inner.read(buf)
    }
}

impl<T: std::io::Write> std::io::Write for Noting<'_, T> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.seen.lock().unwrap().push(self.job.on());
        self.inner.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// A copy tells its I/O job, before every call, which volume the call is on (each read on the
/// source, each write on the destination: a call that hangs then names its volume to the
/// scheduler), and counts each byte as what it was: read, written, read back. Verified against
/// the probe's hash, a copy reads the source once and reads the copy back once; verified byte for
/// byte, it reads the source twice.
#[test]
fn a_copy_tells_its_job_which_volume_each_call_is_on() {
    use crate::import_move::{COPY_CHUNK, copy_in_chunks, copy_verified};
    use crate::io_sched::job::Side;
    let job = io_job();
    let len = 2 * COPY_CHUNK + 5;
    let src: Vec<u8> = (0..len).map(|i| (i % 253) as u8).collect();
    let (reads, writes) = (std::sync::Mutex::new(Vec::new()), std::sync::Mutex::new(Vec::new()));
    let n = crate::memory::with_job(Some(job.clone()), || {
        let mut from = Noting { inner: Trickle(&src), job: &job, seen: &reads };
        let mut to = Noting { inner: CountedWrites::default(), job: &job, seen: &writes };
        copy_in_chunks(&mut from, &mut to).unwrap()
    });
    assert_eq!(n, len as u64);
    let (reads, writes) = (reads.into_inner().unwrap(), writes.into_inner().unwrap());
    assert!(!reads.is_empty() && reads.iter().all(|s| *s == Some(Side::Source)), "{reads:?}");
    assert!(!writes.is_empty() && writes.iter().all(|s| *s == Some(Side::Dest)), "{writes:?}");
    let m = job.moved();
    assert_eq!((m.read, m.written, m.read_back), (len as u64, len as u64, 0));

    let base = temp_dir("sides");
    let path = base.join("a.bin");
    std::fs::write(&path, &src).unwrap();
    let hash = lcc_preview::hash_bytes(&src);
    for (expect, reads) in [(Some(hash), 1u64), (None, 2)] {
        let job = io_job();
        let dst = base.join(format!("copy-{reads}.bin"));
        crate::memory::with_job(Some(job.clone()), || copy_verified(&path, &dst, expect)).unwrap();
        let m = job.moved();
        assert_eq!((m.read, m.written, m.read_back), (reads * len as u64, len as u64, len as u64), "expect {:?}", expect.is_some());
    }
    std::fs::remove_dir_all(&base).unwrap();
}

/// A copy that fails while writing, or comes out different, leaves nothing behind and keeps the
/// source; nothing is catalogued.
#[test]
fn a_failed_or_corrupt_copy_keeps_the_source() {
    for fault in [Fault::FailWrite, Fault::Corrupt] {
        let base = temp_dir(&format!("fail-{fault:?}"));
        let (card, dest) = (base.join("card"), base.join("out"));
        write_png(&card.join("a.png"), 1);
        std::fs::write(card.join("a.xmp"), xmp(2)).unwrap();
        let bytes = std::fs::read(card.join("a.png")).unwrap();
        let mut s = session();
        inject(fault);
        let r = import_move(&mut s, &[&card], &dest, json!({"organize": "flat"}));
        inject(Fault::None);
        assert_eq!(len(&r, "failed"), 1, "{fault:?}: {r}");
        assert_eq!(len(&r, "moved"), 0, "{fault:?}: {r}");
        assert_eq!(s.catalog.len(), 0);
        assert_eq!(std::fs::read(card.join("a.png")).unwrap(), bytes, "{fault:?}: source intact");
        assert!(card.join("a.xmp").is_file());
        assert_eq!(files_under(&dest), Vec::<String>::new(), "{fault:?}: no partial copy left");
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// Issue #96: Import → Copy used a plain unverified copy (and check-then-copy naming that could
/// replace a file). It now gets the same verified copy as Move: a copy that fails or comes out
/// different is removed and reported as a failed import, nothing is catalogued, and the card
/// is untouched; a good copy never replaces an existing file.
#[test]
fn copy_import_verifies_each_copy() {
    let import_copy = |s: &mut Session, card: &Path, dest: &Path| {
        s.execute(
            "library.import",
            &json!({"paths": [card.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": "flat"}),
        )
        .unwrap()
    };
    for fault in [Fault::FailWrite, Fault::Corrupt] {
        let base = temp_dir(&format!("copyfail-{fault:?}"));
        let (card, dest) = (base.join("card"), base.join("out"));
        write_png(&card.join("a.png"), 3);
        let bytes = std::fs::read(card.join("a.png")).unwrap();
        let mut s = session();
        inject(fault);
        let r = import_copy(&mut s, &card, &dest);
        inject(Fault::None);
        assert_eq!(len(&r, "failed"), 1, "{fault:?}: {r}");
        assert_eq!(len(&r, "imported"), 0, "{fault:?}: {r}");
        assert!(r.to_string().contains("the original is untouched"), "{r}");
        assert_eq!(s.catalog.len(), 0);
        assert_eq!(std::fs::read(card.join("a.png")).unwrap(), bytes, "{fault:?}: source intact");
        assert_eq!(files_under(&dest), Vec::<String>::new(), "{fault:?}: no bad copy left");
        let _ = std::fs::remove_dir_all(&base);
    }
    // a good copy: verified, and a taken name gets -1 instead of being replaced
    let base = temp_dir("copyok");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("a.png"), 4);
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("a.png"), b"someone else's file").unwrap();
    let mut s = session();
    let r = import_copy(&mut s, &card, &dest);
    assert_eq!(len(&r, "imported"), 1, "{r}");
    assert_eq!(std::fs::read(dest.join("a.png")).unwrap(), b"someone else's file");
    assert_eq!(std::fs::read(dest.join("a-1.png")).unwrap(), std::fs::read(card.join("a.png")).unwrap());
    let _ = std::fs::remove_dir_all(&base);
}

/// Copy verifies against the probe's content hash (issue #134): the hash, not a re-read of the
/// source, is the reference — a copy that matches the source but not the hash is refused, a
/// corrupted copy is caught, and the file hash agrees with `hash_bytes` across read chunks.
#[test]
fn copy_is_verified_against_the_probe_hash() {
    use crate::import_move::copy_verified;
    let base = temp_dir("copyhash");
    let src = base.join("src.bin");
    // larger than one 1 MB read, not a multiple of it
    let bytes: Vec<u8> = (0..(3 << 20) + 12_345u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    std::fs::write(&src, &bytes).unwrap();
    let good = lcc_preview::hash_bytes(&bytes);
    copy_verified(&src, &base.join("ok.bin"), Some(good)).unwrap();
    assert_eq!(std::fs::read(base.join("ok.bin")).unwrap(), bytes);
    // a hash that doesn't match: refused (a byte compare with the source would have passed)
    let stale = lcc_preview::hash_bytes(b"what the probe read earlier");
    let e = copy_verified(&src, &base.join("stale.bin"), Some(stale)).unwrap_err();
    assert!(e.to_string().contains("differs"), "{e}");
    assert!(!base.join("stale.bin").exists(), "the refused copy is removed");
    // a copy that comes out different: caught by the hash
    inject(Fault::Corrupt);
    let r = copy_verified(&src, &base.join("bad.bin"), Some(good));
    inject(Fault::None);
    assert!(r.is_err());
    assert!(!base.join("bad.bin").exists());
    assert_eq!(std::fs::read(&src).unwrap(), bytes, "the source is untouched");
    let _ = std::fs::remove_dir_all(&base);
}

/// A file replaced after Review Import probed it is not imported on the strength of the old probe:
/// its copy no longer matches the probe's hash, so it's reported as failed and nothing is left.
#[test]
fn copy_import_refuses_a_file_changed_since_the_review() {
    let base = temp_dir("copychanged");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("a.png"), 3);
    let mut s = session();
    let r = s.execute("library.importPreview", &json!({"paths": [card.to_string_lossy()]})).unwrap();
    assert_eq!(r["scanned"], 1, "{r}");
    write_png(&card.join("a.png"), 9); // other pixels
    let r = s
        .execute(
            "library.import",
            &json!({"paths": [card.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": "flat"}),
        )
        .unwrap();
    assert_eq!(len(&r, "imported"), 0, "{r}");
    assert_eq!(len(&r, "failed"), 1, "{r}");
    assert!(r.to_string().contains("changed meanwhile"), "{r}");
    assert_eq!(files_under(&dest), Vec::<String>::new());
    // importing again probes afresh and succeeds
    let r = s
        .execute(
            "library.import",
            &json!({"paths": [card.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": "flat"}),
        )
        .unwrap();
    assert_eq!(len(&r, "imported"), 1, "{r}");
    let _ = std::fs::remove_dir_all(&base);
}

/// A source that can't be removed (a read-only card) stays and is reported; the photo is
/// imported from its copy.
#[test]
fn a_source_that_cannot_be_removed_is_kept_and_reported() {
    let base = temp_dir("ro");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("a.png"), 1);
    let mut s = session();
    inject(Fault::FailRemove);
    let r = import_move(&mut s, &[&card], &dest, json!({"organize": "flat"}));
    inject(Fault::None);
    assert_eq!(len(&r, "imported"), 1, "{r}");
    assert_eq!(len(&r, "moved"), 0, "{r}");
    assert_eq!(len(&r, "kept"), 1, "{r}");
    assert!(r["kept"][0]["reason"].as_str().unwrap().contains("could not remove"), "{r}");
    assert!(card.join("a.png").is_file() && dest.join("a.png").is_file());
    assert_eq!(photo_paths(&s), [dest.join("a.png").to_string_lossy()]);
    let _ = std::fs::remove_dir_all(&base);
}

/// The copy's folder is synced to disk before the original is removed; when that sync fails the original stays
/// and is reported, and the photo is imported from its copy (issue #1501).
#[test]
fn the_original_stays_when_the_copys_folder_cannot_be_synced() {
    let base = temp_dir("dirsync");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("a.png"), 1);
    std::fs::create_dir_all(&dest).unwrap();
    let mut s = session();
    inject(Fault::FailDirSync);
    let r = import_move(&mut s, &[&card], &dest, json!({"organize": "flat"}));
    inject(Fault::None);
    assert_eq!(len(&r, "imported"), 1, "{r}");
    assert_eq!(len(&r, "moved"), 0, "{r}");
    assert!(r["kept"][0]["reason"].as_str().unwrap().contains("durable"), "{r}");
    assert!(card.join("a.png").is_file() && dest.join("a.png").is_file());
    // new folders whose entries can't be synced are taken away again: nothing is left at the destination
    let fresh = base.join("out3");
    write_png(&card.join("c.png"), 3);
    inject(Fault::FailDirSync);
    let _ = import_move(&mut s, &[&card.join("c.png")], &fresh, json!({"organize": "day"}));
    inject(Fault::None);
    assert!(!fresh.exists(), "the folders made for the failed move are gone");
    assert!(card.join("c.png").is_file());
    std::fs::remove_file(card.join("c.png")).unwrap();
    // and with the sync working, nested new folders are made and the original moves
    write_png(&card.join("b.png"), 2);
    let deep = base.join("out2");
    let r = import_move(&mut s, &[&card.join("b.png")], &deep, json!({"organize": "day"}));
    assert_eq!(len(&r, "moved"), 1, "{r}");
    assert!(!card.join("b.png").exists());
    let _ = std::fs::remove_dir_all(&base);
}

/// Import → Copy syncs the copy's folder entry to disk before it counts as imported, as a move does (#1501): a card
/// may be wiped on the strength of the copy. When that sync fails the photo is reported failed and nothing is left at
/// the destination; with the sync working, the same file is imported, into new nested folders too.
#[test]
fn a_copy_whose_folder_cannot_be_synced_is_not_imported() {
    let base = temp_dir("copydirsync");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("a.png"), 1);
    std::fs::create_dir_all(&dest).unwrap();
    let mut s = session();
    let copy = |s: &mut Session, dest: &Path, organize: &str| {
        s.execute(
            "library.import",
            &json!({"paths": [card.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": organize}),
        )
        .unwrap()
    };
    inject(Fault::FailDirSync);
    let r = copy(&mut s, &dest, "flat");
    inject(Fault::None);
    assert_eq!(len(&r, "imported"), 0, "{r}");
    assert_eq!(len(&r, "failed"), 1, "{r}");
    assert!(r.to_string().contains("durable"), "{r}");
    assert_eq!(files_under(&dest), Vec::<String>::new());
    assert!(card.join("a.png").is_file());
    // folders made for a copy whose folder can't be synced are taken away again
    let fresh = base.join("out3");
    inject(Fault::FailDirSync);
    let r = copy(&mut s, &fresh, "day");
    inject(Fault::None);
    assert_eq!(len(&r, "imported"), 0, "{r}");
    assert!(!fresh.exists(), "the folders made for the failed copy are gone");
    // and with the sync working, the copy is imported, nested new folders and all
    let deep = base.join("out2");
    let r = copy(&mut s, &deep, "day");
    assert_eq!(len(&r, "imported"), 1, "{r}");
    assert_eq!(files_under(&deep).len(), 1, "{r}");
    assert!(card.join("a.png").is_file(), "a copy leaves the original");
    let _ = std::fs::remove_dir_all(&base);
}

/// On an SMB share mounted by macOS a folder's full flush fails with ENOTSUP, as a file's does (issue #1407), so a
/// move into a folder on the share kept every original: the folder is synced with a plain `fsync` instead. (Windows
/// journals folder entries itself and syncs nothing.)
#[cfg(unix)]
#[test]
fn a_folder_on_a_share_without_a_full_flush_is_synced_with_fsync() {
    use lcc_catalog::safe_file::{full_sync_unsupported, plain_fsyncs_on_this_thread};
    let base = temp_dir("no-full-flush");
    let before = plain_fsyncs_on_this_thread();
    {
        let _smb = full_sync_unsupported();
        crate::import_move::sync_dir(&base).unwrap();
    }
    assert_eq!(plain_fsyncs_on_this_thread() - before, 1, "the folder falls back to fsync");
    let _ = std::fs::remove_dir_all(&base);
}

/// Duplicates, unreadable files and files that fail (here: a different sidecar already at the
/// destination) keep their sources; the rest of the batch still moves.
#[test]
fn duplicates_and_failures_keep_their_sources() {
    let base = temp_dir("dup");
    let (lib_src, card, dest) = (base.join("old"), base.join("card"), base.join("out"));
    write_png(&lib_src.join("known.png"), 7);
    let mut s = session();
    s.execute("library.import", &json!({"paths": [lib_src.to_string_lossy()]})).unwrap();
    std::fs::create_dir_all(&card).unwrap();
    std::fs::copy(lib_src.join("known.png"), card.join("same.png")).unwrap(); // same bytes
    write_png(&card.join("a.png"), 1);
    std::fs::write(card.join("a.xmp"), xmp(1)).unwrap();
    write_png(&card.join("b.png"), 2);
    std::fs::write(card.join("broken.jpg"), "garbage").unwrap();
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("a.xmp"), xmp(5)).unwrap(); // someone else's sidecar
    let r = import_move(&mut s, &[&card], &dest, json!({"organize": "flat"}));
    assert_eq!(len(&r, "duplicates"), 1, "{r}");
    assert_eq!(len(&r, "failed"), 2, "{r}"); // broken.jpg (unreadable) and a.png (sidecar clash)
    assert_eq!(len(&r, "moved"), 1, "{r}");
    assert_eq!(r["moved"][0]["from"], card.join("b.png").to_string_lossy().as_ref());
    assert_eq!(files_under(&card), ["a.png", "a.xmp", "broken.jpg", "same.png"]);
    assert_eq!(files_under(&dest), ["a.xmp", "b.png"], "a.png's copy was taken back");
    assert_eq!(std::fs::read_to_string(dest.join("a.xmp")).unwrap(), xmp(5), "never overwritten");
    let _ = std::fs::remove_dir_all(&base);
}

/// A taken name gets -1 (never overwritten), its sidecar follows the new name; a file already
/// inside the destination is added where it is, not moved.
#[test]
fn collisions_are_numbered_and_files_in_the_destination_stay() {
    let base = temp_dir("coll");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("a.png"), 1);
    std::fs::write(card.join("a.xmp"), xmp(2)).unwrap();
    write_png(&dest.join("a.png"), 9); // a different photo, same name
    let theirs = std::fs::read(dest.join("a.png")).unwrap();
    write_png(&dest.join("inbox/c.png"), 3);
    let mut s = session();
    let r = import_move(&mut s, &[&card, &dest.join("inbox")], &dest, json!({"organize": "flat"}));
    assert_eq!(len(&r, "imported"), 2, "{r}");
    assert_eq!(len(&r, "moved"), 1, "{r}");
    assert_eq!(len(&r, "kept"), 1, "{r}");
    assert_eq!(files_under(&dest), ["a-1.png", "a-1.xmp", "a.png", "inbox/c.png"]);
    assert_eq!(std::fs::read(dest.join("a.png")).unwrap(), theirs);
    assert!(photo_paths(&s).contains(&dest.join("inbox").join("c.png").to_string_lossy().to_string()));
    let _ = std::fs::remove_dir_all(&base);
}

/// A stem-named sidecar shared with a photo that isn't moved is copied along but stays beside
/// that photo.
#[test]
fn a_shared_sidecar_stays_with_the_photo_left_behind() {
    let base = temp_dir("shared");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("x.png"), 1);
    std::fs::write(card.join("x.tif"), "the other half (not imported)").unwrap();
    std::fs::write(card.join("x.xmp"), xmp(2)).unwrap();
    let mut s = session();
    let r = import_move(&mut s, &[&card.join("x.png")], &dest, json!({"organize": "flat"}));
    assert_eq!(len(&r, "moved"), 1, "{r}");
    assert_eq!(files_under(&dest), ["x.png", "x.xmp"]);
    assert_eq!(files_under(&card), ["x.tif", "x.xmp"]);
    assert!(r["kept"][0]["reason"].as_str().unwrap().contains("x.tif"), "{r}");
    let _ = std::fs::remove_dir_all(&base);
}

/// Into the open library's Originals/ (default destination): the records are saved before the
/// sources go, and are there after reopening. Move needs somewhere to go and never browses.
#[test]
fn move_into_the_library_is_saved_before_sources_go() {
    let base = temp_dir("lib");
    let (card, lib) = (base.join("card"), base.join("lib"));
    write_png(&card.join("a.png"), 1);
    let mut s = session();
    let p = json!({"paths": [card.to_string_lossy()], "mode": "move"});
    assert!(s.execute("library.import", &p).is_err(), "no destination, no library");
    let browse = json!({"paths": [card.to_string_lossy()], "mode": "move", "local": true, "destination": base.join("x").to_string_lossy()});
    assert!(s.execute("library.import", &browse).is_err(), "browsing never moves");
    assert!(card.join("a.png").is_file());
    s.open_library(&lib, false).unwrap();
    let r = s.execute("library.import", &p).unwrap();
    assert_eq!(len(&r, "moved"), 1, "{r}");
    assert!(!card.join("a.png").exists());
    let want = lib.join("Originals").join("2026").join("2026-01-14").join("a.png");
    assert!(want.is_file());
    drop(s);
    let mut again = Session::new().with_fs();
    again.open_library(&lib, false).unwrap();
    assert_eq!(photo_paths(&again), [want.to_string_lossy()]);
    let _ = std::fs::remove_dir_all(&base);
}

/// Issue #1588 (entry 7): the card originals go only once the import's records are on disk. The
/// catalog log is written by a thread of its own, and the desktop doesn't wait for it after each
/// command (`wait_for_catalog_log` off). With that thread stalled (a slow share), the originals
/// must still be there for as long as it holds the import's records; and when its write fails,
/// they stay.
#[test]
fn move_keeps_the_card_originals_until_the_import_is_on_disk() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let base = temp_dir("lib-durable");
    let (card, lib) = (base.join("card"), base.join("lib"));
    write_png(&card.join("a.png"), 1);
    let mut s = session();
    s.wait_for_catalog_log = false;
    s.open_library(&lib, false).unwrap();
    // the log writer stalls for a while, then goes on
    let hold = lcc_catalog::hold_log_writes_under(&lib);
    let released = Arc::new(AtomicBool::new(false));
    let release = {
        let released = released.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(3));
            released.store(true, Ordering::SeqCst);
            drop(hold);
        })
    };
    let r = s.execute("library.import", &json!({"paths": [card.to_string_lossy()], "mode": "move"})).unwrap();
    let gone = !card.join("a.png").exists();
    assert!(!gone || released.load(Ordering::SeqCst), "the original was removed while the import was still waiting to be written: {r}");
    release.join().unwrap();
    assert_eq!(len(&r, "moved"), 1, "{r}");

    // a log write that fails keeps the original, unless a snapshot saved the import after all
    write_png(&card.join("b.png"), 2);
    let fault = lcc_catalog::fail_log_writes_under(&lib);
    let r = s.execute("library.import", &json!({"paths": [card.to_string_lossy()], "mode": "move"}));
    if !card.join("b.png").exists() {
        assert!(s.flush_catalog().is_ok(), "the original was removed while the import isn't on disk: {r:?}");
    } else if let Ok(r) = &r {
        assert!(r["kept"].to_string().contains("could not be saved"), "{r}");
    }
    drop(fault);
    let _ = std::fs::remove_dir_all(&base);
}

/// Issue #367: Import → Copy wrote and verified one file after another on one thread. The copies
/// now run side by side, with the names, order, duplicates and reports a one-by-one copy gives:
/// like-named files take -1, -2… in file order (also against a file already there and a literal
/// `IMG_1-1`), and a file with the content of one copied earlier in the batch is its duplicate
/// (also while that copy is still under way).
#[test]
fn copies_run_side_by_side_with_the_same_outcome() {
    let base = temp_dir("parallel-copy");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("a/IMG_1.png"), 1);
    write_png(&card.join("a/IMG_2.png"), 2);
    write_png(&card.join("b/IMG_1.png"), 3);
    write_png(&card.join("b/IMG_1-1.png"), 4);
    write_png(&card.join("c/IMG_1.png"), 5);
    for i in 0..8u8 {
        write_png(&card.join(format!("d/p{i}.png")), 10 + i);
    }
    // the content of a file whose copy is still under way
    std::fs::create_dir_all(card.join("e")).unwrap();
    std::fs::copy(card.join("d/p3.png"), card.join("e/dup.png")).unwrap();
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("IMG_2.png"), b"someone else's file").unwrap();

    let mut s = session();
    inject(Fault::Slow);
    let r = s
        .execute(
            "library.import",
            &json!({"paths": [card.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": "flat"}),
        )
        .unwrap();
    inject(Fault::None);
    let threads: std::collections::HashSet<_> = crate::import_move::copy_threads().into_iter().collect();
    if std::thread::available_parallelism().map_or(1, |n| n.get()) > 1 {
        assert!(threads.len() > 1, "copies ran on {} thread(s)", threads.len());
    }

    assert_eq!(len(&r, "imported"), 13, "{r}");
    assert_eq!(len(&r, "failed"), 0, "{r}");
    assert_eq!(len(&r, "duplicates"), 1, "{r}");
    assert_eq!(r["duplicates"][0]["reason"], "content");
    assert!(r["duplicates"][0]["path"].as_str().unwrap().ends_with("dup.png"), "{r}");
    // the order of a one-by-one copy (files in name order), each verified
    let expect = [
        ("a/IMG_1.png", "IMG_1.png"),
        ("a/IMG_2.png", "IMG_2-1.png"),
        ("b/IMG_1-1.png", "IMG_1-1.png"),
        ("b/IMG_1.png", "IMG_1-2.png"),
        ("c/IMG_1.png", "IMG_1-3.png"),
    ];
    for (src, dst) in expect {
        assert_eq!(std::fs::read(dest.join(dst)).unwrap(), std::fs::read(card.join(src)).unwrap(), "{src} → {dst}");
    }
    for i in 0..8 {
        assert_eq!(std::fs::read(dest.join(format!("p{i}.png"))).unwrap(), std::fs::read(card.join(format!("d/p{i}.png"))).unwrap());
    }
    assert_eq!(std::fs::read(dest.join("IMG_2.png")).unwrap(), b"someone else's file");
    assert_eq!(files_under(&dest).len(), 14, "{:?}", files_under(&dest));
    // the duplicate names the photo copied from the same content (d/p3); ids follow the file order
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
    assert!(ids.windows(2).all(|w| w[0] < w[1]), "{ids:?}");
    assert_eq!(r["duplicates"][0]["existing"], ids[8], "{r}");
    let first = s.catalog.photo(lcc_catalog::PhotoId(ids[0])).unwrap();
    assert_eq!(first.file_name, "IMG_1.png");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn finish_keeps_the_original_when_the_copy_changed_to_the_same_length() {
    use crate::import_move::{finish, place};
    let base = temp_dir("finish-recheck");
    let (src, dest) = (base.join("card/IMG_1.jpg"), base.join("dest"));
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::write(&src, b"original bytes").unwrap();
    inject(Fault::NoLink);
    let placed = place(&src, &dest, "IMG_1.jpg").unwrap();
    // unchanged copy: the original goes
    assert!(finish(&placed).is_ok());
    assert!(!src.exists());
    // a copy replaced by other bytes of the same length: the original stays
    std::fs::write(&src, b"original bytes").unwrap();
    let placed = place(&src, &dest, "IMG_1.jpg").unwrap();
    std::fs::write(&placed.dst, b"different byte").unwrap();
    assert!(finish(&placed).is_err());
    assert_eq!(std::fs::read(&src).unwrap(), b"original bytes");
    // an original edited meanwhile to other bytes of the same length: it stays too
    let placed = place(&src, &dest, "IMG_1.jpg").unwrap();
    std::fs::write(&src, b"edited  bytes!").unwrap();
    assert!(finish(&placed).is_err());
    assert_eq!(std::fs::read(&src).unwrap(), b"edited  bytes!");
    inject(Fault::None);
    let _ = std::fs::remove_dir_all(&base);
}

/// Issue #1588 (entry 9): the guards that keep the card original. A copy that is gone, or differs
/// past the first MiB, keeps it; a failed move removes only the sidecars it made at the
/// destination, never one that was there before.
#[test]
fn move_guards_keep_the_original_and_sidecars_already_there() {
    use crate::import_move::{finish, place, rollback};
    let base = temp_dir("guards");
    let (card, dest) = (base.join("card"), base.join("dest"));
    std::fs::create_dir_all(&card).unwrap();
    inject(Fault::NoLink);
    // the library copy is gone
    let src = card.join("IMG_1.jpg");
    std::fs::write(&src, b"original bytes").unwrap();
    let placed = place(&src, &dest, "IMG_1.jpg").unwrap();
    std::fs::remove_file(&placed.dst).unwrap();
    assert!(finish(&placed).is_err());
    assert_eq!(std::fs::read(&src).unwrap(), b"original bytes");
    // the copy differs only in its last byte, past the first MiB
    let big = card.join("IMG_2.jpg");
    let mut bytes = vec![7u8; 3 << 20];
    std::fs::write(&big, &bytes).unwrap();
    let placed = place(&big, &dest, "IMG_2.jpg").unwrap();
    if let Some(last) = bytes.last_mut() {
        *last = 8;
    }
    std::fs::write(&placed.dst, &bytes).unwrap();
    assert!(finish(&placed).is_err());
    assert!(big.is_file(), "a copy that differs at its end keeps the original");
    // an identical sidecar already at the destination (the other half of a raw + JPEG pair) stays
    // when the move is taken back
    let (raw, sc) = (card.join("IMG_3.jpg"), card.join("IMG_3.xmp"));
    std::fs::write(&raw, b"raw").unwrap();
    std::fs::write(&sc, xmp(3)).unwrap();
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("IMG_3.xmp"), xmp(3)).unwrap();
    let placed = place(&raw, &dest, "IMG_3.jpg").unwrap();
    assert!(placed.sidecars.iter().all(|s| !s.created), "{placed:?}");
    assert!(rollback(&placed).is_empty());
    assert!(!placed.dst.exists());
    assert_eq!(std::fs::read_to_string(dest.join("IMG_3.xmp")).unwrap(), xmp(3), "the sidecar that was there stays");
    assert!(raw.is_file() && sc.is_file());
    inject(Fault::None);
    let _ = std::fs::remove_dir_all(&base);
}

/// Lightroom Classic's Into Subfolder: the copies go into one folder made inside the destination,
/// the organized folders inside it.
#[test]
fn copies_go_into_the_subfolder_with_the_organized_folders_inside_it() {
    let base = temp_dir("subfolder");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("a.png"), 1);
    write_png(&card.join("b.png"), 2);
    let mut s = session();
    let copy = |s: &mut Session, file: &str, extra: Value| {
        let mut p = json!({"paths": [card.join(file).to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy()});
        if let (Some(o), Some(e)) = (p.as_object_mut(), extra.as_object()) {
            o.extend(e.clone());
        }
        s.execute("library.import", &p)
    };
    let r = copy(&mut s, "a.png", json!({"subfolder": " Trip 2026 ", "organize": "flat"})).unwrap();
    assert_eq!(len(&r, "imported"), 1, "{r}");
    let r = copy(&mut s, "b.png", json!({"subfolder": "Trip 2026"})).unwrap();
    assert_eq!(len(&r, "imported"), 1, "{r}");
    assert_eq!(files_under(&dest), ["Trip 2026/2026/2026-01-14/b.png", "Trip 2026/a.png"]);
    // one folder name, never a path or a way out of the destination
    for bad in ["a/b", "..", "."] {
        let e = copy(&mut s, "a.png", json!({"subfolder": bad})).unwrap_err().to_string();
        assert!(e.contains("subfolder"), "{bad}: {e}");
    }
    // a name with characters a folder can't have is made safe, as a folder template's levels are
    write_png(&card.join("c.png"), 3);
    copy(&mut s, "c.png", json!({"subfolder": "Trip: Rome", "organize": "flat"})).unwrap();
    assert!(dest.join("Trip- Rome").join("c.png").is_file(), "{:?}", files_under(&dest));
    let _ = std::fs::remove_dir_all(&base);
}

/// A raw and its JPEG placed (copied, so source and destination are two files), each with `<file>.xmp`.
fn placed_pair(base: &Path) -> (crate::import_move::Placed, PathBuf, PathBuf) {
    let (card, dest) = (base.join("card"), base.join("out"));
    std::fs::create_dir_all(&card).unwrap();
    for (name, body) in [("a.cr3", "raw"), ("a.jpg", "jpeg"), ("a.jpg.xmp", "jpeg packet"), ("a.cr3.xmp", "raw packet")] {
        std::fs::write(card.join(name), body).unwrap();
    }
    inject(Fault::NoLink);
    let mut placed = crate::import_move::place(&card.join("a.cr3"), &dest, "a.cr3").unwrap();
    crate::import_move::place_companion(&mut placed, &card.join("a.jpg")).unwrap();
    inject(Fault::None);
    (placed, card, dest)
}

/// A companion's sidecar moves with it, and is taken back with it (before: it was copied, then left on the card
/// unmentioned, and left at the destination by a rollback).
#[test]
fn a_companions_sidecar_moves_and_rolls_back_with_it() {
    let base = temp_dir("companion-xmp");
    let (placed, card, dest) = placed_pair(&base);
    assert_eq!(files_under(&dest), ["a.cr3", "a.cr3.xmp", "a.jpg", "a.jpg.xmp"]);
    assert!(crate::import_move::rollback(&placed).is_empty());
    assert_eq!(files_under(&dest), Vec::<String>::new());
    assert_eq!(files_under(&card).len(), 4);

    let (placed, card, _) = placed_pair(&base);
    assert_eq!(crate::import_move::finish(&placed).unwrap(), []);
    assert_eq!(files_under(&card), Vec::<String>::new());
    let _ = std::fs::remove_dir_all(&base);
}

/// Each source goes only while its own copy still holds its bytes: the companion, a sidecar and a companion's
/// sidecar, each spoiled on its own.
#[test]
fn a_source_whose_copy_changed_is_kept() {
    for (spoiled, kept) in [("a.jpg", vec!["a.jpg", "a.jpg.xmp"]), ("a.cr3.xmp", vec!["a.cr3.xmp"]), ("a.jpg.xmp", vec!["a.jpg.xmp"])] {
        for remove in [false, true] {
            let base = temp_dir("changed-copy");
            let (placed, card, dest) = placed_pair(&base);
            if remove {
                std::fs::remove_file(dest.join(spoiled)).unwrap();
            } else {
                std::fs::write(dest.join(spoiled), "something else").unwrap();
            }
            let said = crate::import_move::finish(&placed).unwrap();
            assert_eq!(files_under(&card), kept, "{spoiled} removed {remove}");
            assert!(said.iter().any(|(p, why)| p.ends_with(spoiled) && why.contains("missing or changed")), "{said:?}");
            let _ = std::fs::remove_dir_all(&base);
        }
    }
}

/// The stem sidecar left for a sibling goes afterwards only when its copy is still the same.
#[test]
fn a_left_stem_sidecar_stays_unless_its_copy_is_the_same() {
    let base = temp_dir("left-stem");
    let (card, dest) = (base.join("card"), base.join("out"));
    std::fs::create_dir_all(&card).unwrap();
    std::fs::create_dir_all(&dest).unwrap();
    let sc = crate::import_move::PlacedSidecar { src: card.join("a.xmp"), dst: dest.join("a.xmp"), created: true, stem: true };
    std::fs::write(&sc.src, "packet").unwrap();
    assert_eq!(crate::import_move::finish_left_stem(&sc), Ok(false), "no copy");
    assert!(sc.src.is_file());
    std::fs::write(&sc.dst, "other!").unwrap();
    assert_eq!(crate::import_move::finish_left_stem(&sc), Ok(false), "a different copy");
    assert!(sc.src.is_file());
    std::fs::write(&sc.dst, "packet").unwrap();
    assert_eq!(crate::import_move::finish_left_stem(&sc), Ok(true));
    assert!(!sc.src.exists());
    let _ = std::fs::remove_dir_all(&base);
}

/// A source folder that can't be listed: nothing says whose the stem sidecar is, so it stays; and a photo in such a
/// folder is not moved at all, since its sidecars can't be looked for.
#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_listed_keeps_its_sidecars() {
    use std::os::unix::fs::PermissionsExt;
    let base = temp_dir("unlistable");
    let (card, dest) = (base.join("card"), base.join("out"));
    std::fs::create_dir_all(&card).unwrap();
    std::fs::write(card.join("a.cr3"), "raw").unwrap();
    std::fs::write(card.join("a.xmp"), "packet").unwrap();
    let mode = |m: u32| std::fs::set_permissions(&card, std::fs::Permissions::from_mode(m)).unwrap();
    inject(Fault::NoLink);
    let placed = crate::import_move::place(&card.join("a.cr3"), &dest, "a.cr3").unwrap();
    inject(Fault::None);
    // (write and search, no listing)
    mode(0o300);
    if std::fs::read_dir(&card).is_ok() {
        mode(0o755);
        return; // run by a user no mode stops
    }
    let kept = crate::import_move::finish(&placed);
    let refused = crate::import_move::place(&card.join("a.xmp"), &dest, "b.xmp").map(|_| ());
    mode(0o755);
    let kept = kept.unwrap();
    assert!(kept.iter().any(|(_, why)| why.contains("can't be listed")), "{kept:?}");
    assert!(card.join("a.xmp").is_file() && !card.join("a.cr3").exists());
    assert!(refused.is_err_and(|e| e.contains("sidecars can't be looked for")));
    assert!(!dest.join("b.xmp").exists(), "nothing is left of the refused placement");
    let _ = std::fs::remove_dir_all(&base);
}

/// A link is copied, never hard-linked: the Move removes the link, and the file it pointed at stays where it is.
#[cfg(unix)]
#[test]
fn a_linked_source_is_copied_and_its_target_stays() {
    use std::os::unix::fs::MetadataExt;
    let base = temp_dir("link-src");
    let (card, dest, real) = (base.join("card"), base.join("out"), base.join("real.cr3"));
    std::fs::create_dir_all(&card).unwrap();
    std::fs::write(&real, "raw").unwrap();
    std::os::unix::fs::symlink(&real, card.join("a.cr3")).unwrap();
    let placed = crate::import_move::place(&card.join("a.cr3"), &dest, "a.cr3").unwrap();
    let at = std::fs::symlink_metadata(&placed.dst).unwrap();
    assert!(at.is_file() && at.ino() != std::fs::metadata(&real).unwrap().ino(), "a copy of its own");
    crate::import_move::finish(&placed).unwrap();
    assert!(real.is_file() && std::fs::symlink_metadata(card.join("a.cr3")).is_err());
    assert_eq!(std::fs::read(&placed.dst).unwrap(), b"raw");
    let _ = std::fs::remove_dir_all(&base);
}

/// A raw and its companion take one number: neither ends up beside another photo's file of the same stem.
#[test]
fn a_pair_takes_one_free_name() {
    let base = temp_dir("pair-name");
    let name = |taken: &[&str]| {
        let dir = base.join(taken.join("_"));
        std::fs::create_dir_all(&dir).unwrap();
        for t in taken {
            std::fs::write(dir.join(t), "x").unwrap();
        }
        crate::import_move::pair_name(&dir, "Trip.CR2", Path::new("card/IMG_1.JPG"))
    };
    assert_eq!(name(&[]), "Trip.CR2");
    assert_eq!(name(&["Trip.CR2"]), "Trip-1.CR2");
    assert_eq!(name(&["Trip.JPG"]), "Trip-1.CR2");
    assert_eq!(name(&["Trip.JPG", "Trip-1.CR2"]), "Trip-2.CR2");
    assert_eq!(name(&["Trip.CR2", "Trip-1.JPG"]), "Trip-2.CR2");
    let _ = std::fs::remove_dir_all(&base);
}

/// What a failed placement could not remove from the destination is said.
#[test]
fn a_copy_that_cannot_be_removed_is_named_in_the_error() {
    let base = temp_dir("cleanup");
    let (card, dest) = (base.join("card"), base.join("out"));
    std::fs::create_dir_all(&card).unwrap();
    std::fs::write(card.join("a.cr3"), "raw").unwrap();
    inject(Fault::FailCleanup);
    let placed = crate::import_move::place(&card.join("a.cr3"), &dest, "a.cr3");
    inject(Fault::None);
    let why = placed.map(|_| ()).unwrap_err();
    assert!(why.contains("could not be removed") && why.contains("a.cr3"), "{why}");
    assert!(dest.join("a.cr3").exists() && card.join("a.cr3").is_file());

    // and by the rollback of a placement that succeeded
    let placed = crate::import_move::place(&card.join("a.cr3"), &dest, "b.cr3").unwrap();
    inject(Fault::FailCleanup);
    let left = crate::import_move::rollback(&placed);
    inject(Fault::None);
    assert_eq!(left.len(), 1);
    let _ = std::fs::remove_dir_all(&base);
}

/// The report of a Move says what moved: a companion that stayed is kept, not also moved; and while the records can't
/// be saved (a backup is being built), every source of the pair stays and is named.
#[test]
fn the_report_names_a_kept_companion_as_kept_only() {
    let base = temp_dir("report");
    let (placed, card, dest) = placed_pair(&base);
    std::fs::write(dest.join("a.jpg"), "something else").unwrap();

    let mut s = session();
    s.open_library(base.join("library"), false).unwrap();
    s.start_backup(Some(&base.join("backups")), lcc_catalog::manifest::Reason::Manual).unwrap();
    let mut report = crate::import::ImportReport::default();
    crate::import::finish_moves(&mut s, vec![placed.clone()], 0, &mut report);
    assert_eq!(files_under(&card).len(), 4, "every source stays");
    let kept: Vec<&str> = report.kept.iter().map(|k| k.path.as_str()).collect();
    assert_eq!(kept, [card.join("a.cr3").to_string_lossy(), card.join("a.jpg").to_string_lossy()]);
    assert!(report.moved.is_empty());

    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while s.poll_backup().is_none() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(!s.backup_running());
    let mut report = crate::import::ImportReport::default();
    crate::import::finish_moves(&mut s, vec![placed], 0, &mut report);
    let moved: Vec<&str> = report.moved.iter().map(|m| m.from.as_str()).collect();
    assert_eq!(moved, [card.join("a.cr3").to_string_lossy()]);
    assert!(report.kept.iter().any(|k| k.path == card.join("a.jpg").to_string_lossy()));
    let _ = std::fs::remove_dir_all(&base);
}

/// A volume that won't have a folder flushed (here one that can't be opened to read) keeps the copy made on it: the
/// original stays, so nothing hangs on the flush. (A move asks again before it removes the original.)
#[cfg(unix)]
#[test]
fn a_copy_is_kept_where_the_folder_cannot_be_flushed() {
    use std::os::unix::fs::PermissionsExt;
    let base = temp_dir("copy-no-flush");
    let (card, dest) = (base.join("card"), base.join("out"));
    write_png(&card.join("a.png"), 1);
    std::fs::create_dir_all(&dest).unwrap();
    let mode = |m: u32| std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o300);
    // (permission bits do not bind a root user)
    let binds = std::fs::File::open(&dest).is_err();
    let copied = crate::import_move::copy_new(&card.join("a.png"), &dest, "a.png", None);
    mode(0o755);
    let _ = std::fs::remove_dir_all(&base);
    if !binds {
        lcc_testkit::skip!(System, "the permission bits don't bind here (running as root?)");
        return;
    }
    assert!(copied.is_ok(), "{copied:?}");
}

/// A placement tries the file's own name and then numbers, up to its limit of names: the last one is used, and one past
/// it is not tried, with the original left where it is. A raw and its JPEG look for one number up to the same limit.
#[test]
fn a_placement_tries_its_limit_of_names_and_no_more() {
    use crate::import_move::{MAX_NAMES, NAMES_LIMIT, copy_new, pair_name, place};
    assert_eq!(MAX_NAMES, 100_000);
    let _limit = lcc_testkit::limit::lower(NAMES_LIMIT, 3);
    let names = ["a.png", "a-1.png", "a-2.png"];
    for taken in [1usize, 2, 3] {
        let base = temp_dir(&format!("names-{taken}"));
        let (card, dest) = (base.join("card"), base.join("out"));
        write_png(&card.join("a.png"), 1);
        std::fs::create_dir_all(&dest).unwrap();
        for name in &names[..taken] {
            std::fs::write(dest.join(name), name).unwrap();
        }
        let src = card.join("a.png");
        let placed = place(&src, &dest, "a.png").map(|p| p.dst);
        let copied = copy_new(&src, &dest.join("..").join("out2"), "a.png", None);
        assert!(copied.is_ok(), "an empty folder has every name free");
        match names.get(taken) {
            Some(free) => assert_eq!(placed.unwrap(), dest.join(free), "{taken} taken"),
            None => {
                let why = placed.unwrap_err();
                assert!(why.contains("no free name"), "{why}");
                let why = copy_new(&src, &dest, "a.png", None).unwrap_err();
                assert!(why.contains("no free name"), "{why}");
                assert_eq!(files_under(&dest), ["a-1.png", "a-2.png", "a.png"], "nothing more is made");
            }
        }
        assert!(src.is_file(), "the original stays");
        for name in &names[..taken] {
            assert_eq!(std::fs::read(dest.join(name)).unwrap(), name.as_bytes(), "what was there is not written over");
        }

        // a pair needs both names free: with the JPEG's taken as far as the raw's, the next number is taken together
        let pair = base.join("pair");
        std::fs::create_dir_all(&pair).unwrap();
        for i in 0..taken {
            std::fs::write(pair.join(if i == 0 { "b.jpg".to_string() } else { format!("b-{i}.jpg") }), b"jpg").unwrap();
        }
        let want = ["b.cr3", "b-1.cr3", "b-2.cr3"];
        // (none free for both: the name asked for, and the placement then numbers the companion on its own)
        let want = want.get(taken).copied().unwrap_or("b.cr3");
        assert_eq!(pair_name(&pair, "b.cr3", Path::new("card/b.jpg")), want, "{taken} taken");
        let _ = std::fs::remove_dir_all(&base);
    }
}

/// Every file under `dir` with its bytes.
#[cfg(unix)]
fn contents(dir: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    files_under(dir).into_iter().map(|f| (f.clone(), std::fs::read(dir.join(&f)).unwrap())).collect()
}

/// A raw with the JPEG `bytes` beside it, on `card`.
fn raw_and_jpeg(card: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(card).unwrap();
    let dng = crate::tests_xmp::synthetic_dng_with(None, lcc_meta::Metadata { title: Some("held".into()), ..Default::default() });
    std::fs::write(card.join("r.DNG"), dng).unwrap();
    std::fs::write(card.join("r.JPG"), bytes).unwrap();
}

fn small_jpeg(value: u8) -> Vec<u8> {
    let pixels = [value; 12];
    lcc_codecs::encode_jpeg(&lcc_codecs::EncodeImage::new(2, 2, 3, lcc_codecs::Samples::U8(&pixels)), 90, Default::default(), &Default::default())
        .unwrap()
}

/// A Move stopped between a raw and its JPEG leaves the JPEG on the card, with the library already holding its bytes
/// as the raw's companion: the next Move adds no second copy, and leaves the file. Only the very bytes count.
#[test]
fn a_jpeg_the_library_holds_as_a_companion_is_not_imported_again() {
    let jpeg = small_jpeg(10);
    // (case, the name on the card, its bytes, extra import options, whether it is a photo afterwards)
    let cases: [(&str, &str, Vec<u8>, Value, bool); 7] = [
        ("same", "r.JPG", jpeg.clone(), json!({}), false),
        // filed somewhere else this time: found by its name
        ("name", "r.JPG", jpeg.clone(), json!({"organize": "elsewhere/{date:%Y}"}), false),
        // under another name it is not looked for: the review could not know where it would be filed
        ("renamed", "other.JPG", jpeg.clone(), json!({"organize": "flat"}), true),
        ("copy", "r.JPG", jpeg.clone(), json!({"mode": "copy"}), false),
        ("add", "r.JPG", jpeg.clone(), json!({"mode": "add"}), false),
        ("other-bytes", "r.JPG", small_jpeg(200), json!({}), true),
        ("duplicates-asked-for", "r.JPG", jpeg.clone(), json!({"importDuplicates": true}), true),
    ];
    for (case, name, bytes, extra, imported) in cases {
        let base = temp_dir(&format!("held-{case}"));
        let (card, dest) = (base.join("card"), base.join("dest"));
        raw_and_jpeg(&card, &jpeg);
        let mut s = session();
        let r = import_move(&mut s, &[&card], &dest, json!({"organize": "flat"}));
        assert_eq!(len(&r, "moved"), 2, "{case}: {r}");
        let raw = r["imported"][0].as_u64().unwrap();
        std::fs::write(card.join(name), &bytes).unwrap();
        let photos = s.catalog.len();

        // the review says what the import will do
        let review = crate::import::scan_report(&mut s, &[card.to_string_lossy().to_string()]).candidates;
        let c = review.iter().find(|c| c.name == name).unwrap();
        let held = name == "r.JPG" && bytes == jpeg;
        assert_eq!((c.duplicate.as_deref(), c.existing), (held.then_some("content"), held.then_some(raw)), "{case}: {c:?}");

        let r = import_move(&mut s, &[&card], &dest, extra);
        assert_eq!(s.catalog.len(), photos + usize::from(imported), "{case}: {r}");
        if !imported {
            assert!(card.join(name).is_file(), "{case}: nothing is removed from the card");
            assert_eq!(r["duplicates"][0]["reason"], "companion", "{case}: {r}");
            assert_eq!(r["duplicates"][0]["existing"], raw, "{case}: {r}");
        }
        let _ = std::fs::remove_dir_all(base);
    }
    // a companion that is gone, or whose photo is in Recently Deleted, holds nothing back
    for case in ["gone", "deleted"] {
        let base = temp_dir(&format!("held-{case}"));
        let (card, dest) = (base.join("card"), base.join("dest"));
        raw_and_jpeg(&card, &jpeg);
        let mut s = session();
        let r = import_move(&mut s, &[&card], &dest, json!({"organize": "flat"}));
        let raw = r["imported"][0].as_u64().unwrap();
        if case == "gone" {
            std::fs::remove_file(dest.join("r.JPG")).unwrap();
        } else {
            s.execute("photo.delete", &json!({"ids": [raw]})).unwrap();
        }
        std::fs::write(card.join("r.JPG"), &jpeg).unwrap();
        let photos = s.catalog.len();
        let r = import_move(&mut s, &[&card], &dest, json!({}));
        assert_eq!(s.catalog.len(), photos + 1, "{case}: {r}");
        let _ = std::fs::remove_dir_all(base);
    }
}

/// A Lightroom catalog that lists only a JPEG with the bytes of a companion the library holds gets a record of that
/// JPEG: a duplicate's record is built from the record it duplicates, and a companion's holder is the raw, so deleting
/// the raw would have trashed the catalog's file.
#[test]
fn a_catalog_jpeg_the_library_holds_as_a_companion_is_not_recorded_as_the_raw() {
    use crate::lightroom_fixture::{Field, one_photo, text, write};
    let jpeg = small_jpeg(10);
    let base = temp_dir("held-catalog");
    let (card, dest) = (base.join("card"), base.join("dest"));
    raw_and_jpeg(&card, &jpeg);
    let mut s = session();
    let r = import_move(&mut s, &[&card], &dest, json!({"organize": "flat"}));
    let raw = r["imported"][0].as_u64().unwrap();
    // the newest holder of the companion is a virtual copy of the raw
    s.execute("photo.virtualCopy", &json!({"ids": [raw]})).unwrap();

    let file = base.join("lr").join("Photos").join("r.JPG");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, &jpeg).unwrap();
    let mut tables = one_photo(&base.join("lr"), "s = { Exposure2012 = 1 }");
    for table in &mut tables {
        if table.name == "AgLibraryFile" {
            table.rows[0] = vec![Field::Integer(1), text("file-1"), text("r"), text("JPG"), Field::Integer(1), text("r.JPG")];
        }
        if table.name == "Adobe_images" {
            table.rows[0][2] = text("JPG");
        }
    }
    let catalog = base.join("test.lrcat");
    write(&catalog, &tables);
    let before: Vec<_> = s.catalog.photos().map(|p| p.id).collect();
    let r = s.execute("library.importLightroom", &json!({"path": catalog})).unwrap();

    let new: Vec<_> = s.catalog.photos().filter(|p| !before.contains(&p.id)).collect();
    assert_eq!(new.len(), 1, "{r}");
    let p = new[0];
    assert_eq!((p.file_name.as_str(), p.kind, p.copy_of, p.companion_jpeg.as_deref()), ("r.JPG", lcc_catalog::MediaKind::Image, None, None), "{r}");
    assert_eq!(p.file_size, jpeg.len() as u64, "{r}");
    let _ = std::fs::remove_dir_all(base);
}

/// A JPEG beside a raw is that raw's companion, to the review as to the import, even with the bytes of a companion the
/// library holds.
#[test]
fn a_jpeg_beside_a_raw_is_not_taken_for_a_held_companion() {
    let jpeg = small_jpeg(10);
    let base = temp_dir("held-beside");
    let (card, again, dest) = (base.join("card"), base.join("again"), base.join("dest"));
    raw_and_jpeg(&card, &jpeg);
    let mut s = session();
    import_move(&mut s, &[&card], &dest, json!({"organize": "flat"}));
    std::fs::create_dir_all(&again).unwrap();
    let dng = crate::tests_xmp::synthetic_dng_with(None, lcc_meta::Metadata { title: Some("another".into()), ..Default::default() });
    std::fs::write(again.join("r.DNG"), dng).unwrap();
    std::fs::write(again.join("r.JPG"), &jpeg).unwrap();
    let review = crate::import::scan_report(&mut s, &[again.to_string_lossy().to_string()]).candidates;
    let c = review.iter().find(|c| c.name == "r.JPG").unwrap();
    assert_eq!((c.duplicate.as_deref(), c.companion_of.is_some()), (None, true), "{c:?}");
    let r = import_move(&mut s, &[&again], &dest, json!({"organize": "flat"}));
    assert_eq!(len(&r, "duplicates"), 0, "{r}");
    let _ = std::fs::remove_dir_all(base);
}

/// A card with each shape a move handles: a photo with a stem sidecar, one with its own sidecar, two photos sharing a
/// stem sidecar, and a raw with its companion JPEG and the JPEG's sidecar.
#[cfg(unix)]
fn mixed_card(card: &Path) {
    write_png(&card.join("a.png"), 1);
    std::fs::write(card.join("a.xmp"), xmp(1)).unwrap();
    write_png(&card.join("b.png"), 2);
    std::fs::write(card.join("b.png.xmp"), xmp(2)).unwrap();
    write_png(&card.join("s.png"), 3);
    let pixels = [200u8; 12];
    let jpeg = lcc_codecs::encode_jpeg(
        &lcc_codecs::EncodeImage::new(2, 2, 3, lcc_codecs::Samples::U8(&pixels)),
        90,
        Default::default(),
        &Default::default(),
    )
    .unwrap();
    std::fs::write(card.join("s.jpg"), &jpeg).unwrap();
    std::fs::write(card.join("s.xmp"), xmp(3)).unwrap();
    let dng = crate::tests_xmp::synthetic_dng_with(None, lcc_meta::Metadata { title: Some("r".into()), ..Default::default() });
    std::fs::write(card.join("r.DNG"), dng).unwrap();
    std::fs::write(card.join("r.JPG"), [jpeg.as_slice(), b"companion"].concat()).unwrap();
    std::fs::write(card.join("r.JPG.xmp"), xmp(4)).unwrap();
}

/// The files the catalog points at: each photo's own, and its companion JPEG.
#[cfg(unix)]
fn recorded_files(s: &Session) -> Vec<PathBuf> {
    let companions = s.catalog.photos().filter_map(|p| p.companion_jpeg.clone());
    photo_paths(s).into_iter().chain(companions).map(PathBuf::from).collect()
}

/// A move killed before each of its file operations, the catalog's save among them, over hard links and over verified
/// copies. After every kill: each file of the card is still on the card or in the library; the library opens and each
/// file it records is there, whole; a photo is gone from the card only if a saved record holds its bytes, and a sidecar
/// only if its bytes are beside such a photo. Then the next move leaves every photo recorded, and names each one that it
/// leaves on the card. (What it does not name: a sidecar left alone on the card, whose copy is in the library.)
///
/// Not on Windows: the picture of the kill is a copy of the open library, and Windows refuses to read its locked store.
#[cfg(unix)]
#[test]
fn a_move_killed_at_every_operation_loses_nothing_and_the_next_one_recovers_it() {
    let photos = ["a.png", "b.png", "s.png", "s.jpg", "r.DNG", "r.JPG"];
    for copying in [false, true] {
        let mut n = 1;
        let (mut saved_and_kept, mut partly_removed) = (0, 0);
        loop {
            let what = format!("{} op {n}", if copying { "copies" } else { "links" });
            let base = temp_dir(&format!("kill-{copying}"));
            let (card, lib) = (base.join("card"), base.join("lib"));
            mixed_card(&card);
            let originals = contents(&card);
            let params = json!({"paths": [card.to_string_lossy()], "mode": "move"});
            if copying {
                inject(Fault::NoLink);
            }
            let watch = lcc_testkit::crash::Crash::at(&base, n);
            {
                let mut s = session();
                s.open_library(&lib, false).unwrap();
                let r = s.execute("library.import", &params).unwrap();
                assert_eq!((len(&r, "moved"), len(&r, "kept"), len(&r, "failed")), (6, 0, 0), "{what}: {r}");
            }
            inject(Fault::None);
            if !watch.strike().unwrap() {
                assert!(files_under(&card).is_empty(), "{what}: an undisturbed move empties the card");
                break;
            }
            let held = |dir: &Path| contents(dir).into_values().collect::<Vec<_>>();
            let nothing_lost = |when: &str| {
                let now = [held(&card), held(&lib)].concat();
                for (name, bytes) in &originals {
                    assert!(now.contains(bytes), "{what} {when}: {name} is nowhere");
                }
            };
            nothing_lost("after the kill");

            let mut s = session();
            s.open_library(&lib, false).unwrap_or_else(|e| panic!("{what}: the library doesn't open: {e}"));
            let records = recorded_files(&s);
            let recorded: Vec<Vec<u8>> =
                records.iter().map(|p| std::fs::read(p).unwrap_or_else(|e| panic!("{what}: {}: {e}", p.display()))).collect();
            for bytes in &recorded {
                assert!(originals.values().any(|o| o == bytes), "{what}: a record of a file that is not whole");
            }
            let left = contents(&card);
            for (name, bytes) in originals.iter().filter(|(name, _)| !left.contains_key(*name)) {
                if photos.contains(&name.as_str()) {
                    assert!(recorded.contains(bytes), "{what}: {name} left the card with no saved record of it");
                } else {
                    let beside = records.iter().any(|p| {
                        let mut own = p.clone().into_os_string();
                        own.push(".xmp");
                        [p.with_extension("xmp"), PathBuf::from(own)].iter().any(|x| std::fs::read(x).is_ok_and(|b| b == *bytes))
                    });
                    assert!(beside, "{what}: {name} left the card and no copy of it is beside a recorded photo");
                }
            }
            saved_and_kept += usize::from(!records.is_empty() && left.len() == originals.len());
            partly_removed += usize::from(left.len() < originals.len());

            let r = s.execute("library.import", &params).unwrap_or_else(|e| panic!("{what}: the next move: {e}"));
            nothing_lost("after the next move");
            let now: Vec<Vec<u8>> = recorded_files(&s).iter().map(|p| std::fs::read(p).unwrap()).collect();
            for name in photos {
                assert!(now.contains(&originals[name]), "{what}: {name} is not in the library after the next move: {r}");
            }
            let twice = now.iter().filter(|b| **b == originals["r.JPG"]).count();
            assert_eq!(twice, 1, "{what}: the companion JPEG came in twice: {r}");
            let told = ["duplicates", "kept", "failed", "companions"].map(|k| r[k].to_string()).concat();
            for name in files_under(&card).iter().filter(|name| photos.contains(&name.as_str())) {
                assert!(told.contains(name.as_str()), "{what}: {name} stays on the card and nothing says so: {r}");
            }
            drop(s);
            let _ = std::fs::remove_dir_all(&base);
            n += 1;
        }
        assert!(n > if copying { 40 } else { 20 }, "{n} kill points (copying: {copying})");
        assert!(saved_and_kept > 0 && partly_removed > 5, "the sweep reached the save and the removals");
    }
}
