//! Taking one file out of a zip on disk, for a downloaded model: the reading and every check is [`lcc_zipread`]; this is
//! the file-writing end (a temporary file beside the destination, [`crate::staging`], so `dest` is untouched when
//! anything fails).

use std::path::Path;

/// Why a file could not be taken out of an archive (the one error of [`lcc_zipread`]).
pub use lcc_zipread::ZipError as ArchiveError;

/// Take the file called `name` out of the archive at `archive` and write it to `dest` (through a temporary file next
/// to it, [`crate::staging`]; `dest` is untouched when this fails); `max_bytes` bounds its stored and its extracted
/// size. Returns the number of bytes written.
pub fn extract(archive: &Path, name: &str, dest: &Path, max_bytes: u64) -> Result<u64, ArchiveError> {
    let mut f = std::io::BufReader::new(std::fs::File::open(archive)?);
    let dir = lcc_zipread::read_directory(&mut f, lcc_zipread::MAX_DIRECTORY)?;
    let entry = dir.find(name)?;
    crate::staging::write_through_temp(dest, |out| lcc_zipread::extract_to(&mut f, &dir, entry, max_bytes, out).map(|_| ()))?;
    Ok(entry.size)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn make_zip(files: &[(&str, &[u8], bool)]) -> Vec<u8> {
        lcc_zipread::fixtures::zip(files)
    }

    use lcc_zipread::fixtures::{places, set32};

    /// A scratch folder for one test; the archive is `a.zip` in it and the files go beside it.
    struct Scratch(std::path::PathBuf);
    impl Scratch {
        fn new(name: &str) -> Scratch {
            static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let d = std::env::temp_dir().join(format!("lc-denoise-zip-{name}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Scratch(d)
        }
        fn zip(&self, bytes: &[u8]) -> std::path::PathBuf {
            let p = self.0.join("a.zip");
            std::fs::write(&p, bytes).unwrap();
            p
        }
        fn out(&self) -> std::path::PathBuf {
            self.0.join("out.onnx")
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn format_err(r: Result<u64, ArchiveError>) -> String {
        match r {
            Err(ArchiveError::Format(why)) => why,
            other => panic!("expected a format error, got {other:?}"),
        }
    }

    #[test]
    fn a_stored_and_a_deflated_file_come_out_whole() {
        let big: Vec<u8> = (0..200_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let zip = make_zip(&[("m/config.json", b"{}", false), ("m/model.onnx", &big, true), ("m/other.onnx", b"zz", true)]);
        let s = Scratch::new("whole");
        let (a, out) = (s.zip(&zip), s.out());
        assert_eq!(extract(&a, "model.onnx", &out, 1 << 20).unwrap(), big.len() as u64);
        assert_eq!(std::fs::read(&out).unwrap(), big);
        assert_eq!(extract(&a, "m/config.json", &out, 1 << 20).unwrap(), 2);
        assert_eq!(std::fs::read(&out).unwrap(), b"{}");
        // a name must match whole path parts: `del.onnx` is not `model.onnx`
        assert!(matches!(extract(&a, "del.onnx", &out, 1 << 20), Err(ArchiveError::Missing(_))));
        assert!(matches!(extract(&a, "nothing", &out, 1 << 20), Err(ArchiveError::Missing(_))));
    }

    /// The limit the caller passes is the only one: an entry the archive claims is bigger than any fixed cap of ours
    /// (a manifest takes models up to `MAX_MODEL_BYTES`) is refused only because the file is not that long, with no
    /// memory reserved for the claim first.
    #[test]
    fn no_hidden_cap_and_a_claimed_length_is_checked_against_the_real_file() {
        let s = Scratch::new("claim");
        let mut zip = make_zip(&[("model.onnx", &[7u8; 100], false)]);
        let (cd, _) = places(&zip);
        let big = 300 * 1024 * 1024u32;
        set32(&mut zip, cd + 20, big);
        set32(&mut zip, cd + 24, big);
        let a = s.zip(&zip);
        let why = format_err(extract(&a, "model.onnx", &s.out(), crate::manifest::MAX_MODEL_BYTES));
        assert!(why.contains("runs past the end"), "{why}");
        assert!(!s.out().exists());
        // and with the manifest's own limit, a claim just over it is refused as too large
        let over = u32::try_from(crate::manifest::MAX_MODEL_BYTES + 1).unwrap();
        set32(&mut zip, cd + 24, over);
        let a = s.zip(&zip);
        assert!(format_err(extract(&a, "model.onnx", &s.out(), crate::manifest::MAX_MODEL_BYTES)).contains("larger than allowed"));
    }

    #[test]
    fn a_destination_that_already_ends_in_part_is_staged_under_another_name() {
        let s = Scratch::new("part");
        let zip = make_zip(&[("m/model.onnx", &[5u8; 3000], true)]);
        let a = s.zip(&zip);
        let dest = s.0.join("model.onnx.part");
        std::fs::write(&dest, b"an earlier staging file").unwrap();
        assert_eq!(extract(&a, "model.onnx", &dest, 1 << 20).unwrap(), 3000);
        assert_eq!(std::fs::read(&dest).unwrap(), vec![5u8; 3000]);
        let mut left: Vec<String> = std::fs::read_dir(&s.0).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["a.zip", "model.onnx.part"], "no temporary file is left");
    }

    #[test]
    fn a_failed_extraction_leaves_the_destination_alone() {
        let s = Scratch::new("failed");
        let dest = s.out();
        std::fs::write(&dest, b"the model that works").unwrap();
        let mut zip = make_zip(&[("model.onnx", &[3u8; 4000], true)]);
        let n = zip.len();
        // damage the deflated bytes (after the 30 + 10 byte local header): the CRC or the stream notices
        zip[40 + 2] ^= 0xff;
        let a = s.zip(&zip);
        assert!(extract(&a, "model.onnx", &dest, 1 << 20).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"the model that works");
        assert_eq!(std::fs::read_dir(&s.0).unwrap().count(), 2, "only the archive and the destination remain ({n} bytes)");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_planted_where_the_file_is_staged_is_not_written_through() {
        let s = Scratch::new("planted");
        let (victim, dest) = (s.0.join("victim"), s.out());
        std::fs::write(&victim, b"keep").unwrap();
        std::os::unix::fs::symlink(&victim, crate::staging::temp_name(&dest)).unwrap();
        let a = s.zip(&make_zip(&[("model.onnx", &[1u8; 100], true)]));
        extract(&a, "model.onnx", &dest, 1 << 20).unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert_eq!(std::fs::read(&dest).unwrap(), vec![1u8; 100]);
    }

    /// The engine stages the model as `model.onnx.part` and passes that as the destination: a link planted at that name
    /// is replaced by the finished file, never written through.
    #[cfg(unix)]
    #[test]
    fn a_link_planted_at_a_part_destination_is_replaced_not_written_through() {
        let s = Scratch::new("planted-dest");
        let (victim, dest) = (s.0.join("victim"), s.0.join("model.onnx.part"));
        std::fs::write(&victim, b"keep").unwrap();
        std::os::unix::fs::symlink(&victim, &dest).unwrap();
        let a = s.zip(&make_zip(&[("model.onnx", &[1u8; 100], true)]));
        extract(&a, "model.onnx", &dest, 1 << 20).unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert_eq!(std::fs::read(&dest).unwrap(), vec![1u8; 100]);
        assert!(!std::fs::symlink_metadata(&dest).unwrap().file_type().is_symlink());
    }

    /// Opt-in: `LC_DENOISE_DTMODEL=<rawdenoise-nind.dtmodel> cargo test -p lcc-denoise -- --ignored archive`
    #[test]
    #[ignore = "needs the real download: set LC_DENOISE_DTMODEL"]
    fn the_real_download_gives_the_model_it_should() {
        let Some(path) = std::env::var_os("LC_DENOISE_DTMODEL") else { return };
        let known = crate::known::find("rawnind-bayer").unwrap();
        let (d, entry) = (known.download.unwrap(), known.entry.unwrap());
        assert_eq!(crate::hash::sha256_file(Path::new(&path)).unwrap(), d.sha256);
        let s = Scratch::new("real");
        let out = s.out();
        let n = extract(Path::new(&path), entry, &out, crate::manifest::MAX_MODEL_BYTES).unwrap();
        assert_eq!(Some(n), known.manifest.size_bytes);
        assert_eq!(Some(crate::hash::sha256_file(&out).unwrap()), known.manifest.sha256);
    }

    #[test]
    fn damaged_and_hostile_archives_are_errors_not_panics() {
        let zip = make_zip(&[("m/model.onnx", &vec![9u8; 5000], true)]);
        let s = Scratch::new("hostile");
        let (a, out) = (s.0.join("a.zip"), s.out());
        // cut at every length
        for n in 0..zip.len() {
            std::fs::write(&a, &zip[..n]).unwrap();
            assert!(extract(&a, "model.onnx", &out, 1 << 20).is_err(), "cut at {n}");
        }
        // one byte changed anywhere, by values that set and clear every bit (flags and the 0xff.. sentinels among them):
        // an error, or (when it falls in an unused field) the right file, never a panic or another file
        for mask in [0x5au8, 0xff, 0x01, 0x80] {
            for at in 0..zip.len() {
                let mut bad = zip.clone();
                bad[at] ^= mask;
                std::fs::write(&a, &bad).unwrap();
                let _ = std::fs::remove_file(&out);
                if extract(&a, "model.onnx", &out, 1 << 20).is_ok() {
                    assert_eq!(std::fs::read(&out).unwrap(), vec![9u8; 5000], "a changed byte at {at} (^{mask:#x}) gave another file");
                }
            }
        }
        // not a zip at all, and an empty file
        for junk in [Vec::new(), b"PK".to_vec(), vec![0u8; 100_000]] {
            std::fs::write(&a, junk).unwrap();
            assert!(extract(&a, "model.onnx", &out, 1 << 20).is_err());
        }
        assert!(extract(&s.0.join("missing.zip"), "model.onnx", &out, 1 << 20).is_err());
    }
}
