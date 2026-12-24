//! Which model an installer installed, as a number that is the same in every launch for the same files and another
//! when a file is replaced: what the render caches key a picture made with an AI model by
//! (`media::models_identity` mixes what the installers record: [`lcc_pipeline::auto_mask::install_model`]).

use std::path::Path;

use lcc_preview::Hasher128;

/// The identity of the model whose `files` (names) are in `dir`: a hash of the folder's path and, for each file, its
/// name and version ([`crate::files::file_version`]: the length and modification time in nanoseconds, the one
/// definition of "the same file" the film-input memo and the stand-in keys use). One `stat` per file, taken by the
/// installer when it installs (never by a render or the session's keys, which only read the number the installer
/// recorded). A file that cannot be read has version 0, which no file has, so a model that is there again is another
/// identity.
///
/// The same files in the same place read the same in every launch; a file replaced in place (another length, or the
/// same length written later) is another identity, where the file system keeps a modification time. One that keeps
/// none (or has one before 1970) has the version of its length alone, tagged as a file with no time so it is never
/// taken for one written at the epoch, and a replacement of the same length is not another identity: the limit of the
/// stamp. A model the installer loads lazily is the one it saw here, and a file replaced while the app runs is not
/// looked at again: it is named by its new stat in the next launch.
pub(crate) fn model_identity<'a>(dir: &Path, files: impl IntoIterator<Item = &'a str>) -> u64 {
    let mut h = Hasher128::new();
    h.str(&dir.to_string_lossy());
    for name in files {
        h.str(name).u64(crate::files::file_version(dir.join(name)));
    }
    h.finish().0 as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;
    use std::time::Duration;

    const FILES: [&str; 2] = ["config.json", "model.safetensors"];

    /// A folder with a model's files: `weights` bytes in the weights file.
    fn folder(tag: &str, weights: usize) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lcc-model-identity-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), b"{}").unwrap();
        std::fs::write(dir.join("model.safetensors"), vec![7u8; weights]).unwrap();
        dir
    }

    fn set_time(path: &Path, to: std::time::SystemTime) {
        std::fs::File::options().write(true).open(path).unwrap().set_modified(to).unwrap();
    }

    /// The same files in the same place are the same model in every launch, and a file replaced in place is another.
    #[test]
    fn a_model_is_the_same_for_the_same_files_and_another_for_a_replaced_one() {
        let dir = folder("replace", 100);
        let weights = dir.join("model.safetensors");
        let t0 = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        set_time(&weights, t0);
        let first = model_identity(&dir, FILES);
        assert_ne!(first, 0);
        assert_eq!(first, model_identity(&dir, FILES), "read twice: the same (nothing a launch counts is in it)");
        // another length at the same time (a different file written back with the old time)
        std::fs::write(&weights, vec![7u8; 101]).unwrap();
        set_time(&weights, t0);
        let longer = model_identity(&dir, FILES);
        assert_ne!(longer, first, "another length is another model");
        // the same length written later (a model of the same size from another release)
        std::fs::write(&weights, vec![9u8; 100]).unwrap();
        set_time(&weights, t0 + Duration::from_secs(3600));
        let later = model_identity(&dir, FILES);
        assert_ne!(later, first, "the same length, written later");
        assert_ne!(later, longer);
        // a sub-second difference counts (a file system with finer clocks than a second)
        set_time(&weights, t0 + Duration::from_secs(3600) + Duration::from_millis(5));
        assert_ne!(model_identity(&dir, FILES), later, "the time is read to the nanosecond the file system keeps");
        // the other file of the model
        set_time(&weights, t0);
        std::fs::write(&weights, vec![7u8; 100]).unwrap();
        set_time(&weights, t0);
        assert_eq!(model_identity(&dir, FILES), first, "put back as it was: the model it was (a picture kept under it is found)");
        std::fs::write(dir.join("config.json"), b"{ }").unwrap();
        assert_ne!(model_identity(&dir, FILES), first, "any file of the model counts");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A model file whose modification time is before 1970 (the file system keeps none that this code can read) is not
    /// the same as one written at the epoch: the missing time is tagged, as an unreadable file is, so a model replaced
    /// by another does not keep the identity of one stamped at the epoch's second.
    #[test]
    fn a_file_without_a_readable_time_is_not_one_written_at_the_epoch() {
        let dir = folder("no-time", 100);
        let weights = dir.join("model.safetensors");
        let day = Duration::from_secs(86_400);
        set_time(&dir.join("config.json"), std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000));
        set_time(&weights, std::time::UNIX_EPOCH);
        let at_epoch = model_identity(&dir, FILES);
        let before = std::fs::File::options().write(true).open(&weights).unwrap().set_modified(std::time::UNIX_EPOCH - day);
        if let Err(e) = before {
            lcc_testkit::skip!(System, "this filesystem keeps no time before 1970 ({e})");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let no_time = model_identity(&dir, FILES);
        assert_ne!(no_time, at_epoch, "no readable time is not the epoch");
        assert_eq!(no_time, model_identity(&dir, FILES), "and it reads the same every time (the same launch and the next)");
        // the limit of such a stamp: the length alone is what is seen, so another length is another model
        std::fs::write(&weights, vec![7u8; 101]).unwrap();
        set_time(&weights, std::time::UNIX_EPOCH - day);
        assert_ne!(model_identity(&dir, FILES), no_time, "another length still counts");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The same file in another folder is another model (a changed choice of model, a moved models folder), and a file
    /// that is not there is not the one that is.
    #[test]
    fn another_path_or_a_missing_file_is_another_model() {
        let (a, b) = (folder("path-a", 100), folder("path-b", 100));
        let t0 = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for dir in [&a, &b] {
            for file in FILES {
                set_time(&dir.join(file), t0);
            }
        }
        assert_ne!(model_identity(&a, FILES), model_identity(&b, FILES), "the same bytes and times in another place");
        let there = model_identity(&a, FILES);
        std::fs::remove_file(a.join("model.safetensors")).unwrap();
        let gone = model_identity(&a, FILES);
        assert_ne!(gone, there);
        assert_ne!(gone, 0, "unreadable files still name something");
        assert_ne!(model_identity(&a, ["config.json"]), model_identity(&a, FILES), "which files are asked about counts");
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }
}
