//! Which model an installer installed, as a number that is the same in every launch for the same files and another
//! when a file is replaced: what the render caches key a picture made with an AI model by
//! ([`lcc_pipeline::auto_mask::models_identity`]).

use std::path::Path;
use std::time::UNIX_EPOCH;

use lcc_preview::Hasher128;

/// The identity of the model whose `files` (names) are in `dir`: a hash of the folder's path and, for each file, its
/// name, length and modification time (in nanoseconds). One `stat` per file, taken by the installer when it installs
/// (never by a render or the session's keys, which only read the number the installer recorded). A file that cannot be
/// read is part of it as missing, so a model that is there again is another identity.
///
/// The same files in the same place read the same in every launch; a file replaced in place (another length, or the
/// same length written later) is another identity. A model the installer loads lazily is the one it saw here: a file
/// swapped between the install and the first run is named by its new stat in the next launch.
pub(crate) fn model_identity<'a>(dir: &Path, files: impl IntoIterator<Item = &'a str>) -> u64 {
    let mut h = Hasher128::new();
    h.str(&dir.to_string_lossy());
    for name in files {
        h.str(name);
        match std::fs::metadata(dir.join(name)) {
            Ok(m) => {
                let (secs, nanos) =
                    m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or((0, 0), |d| (d.as_secs(), d.subsec_nanos()));
                h.u64(1).u64(m.len()).u64(secs).u64(u64::from(nanos));
            }
            Err(_) => {
                h.u64(0);
            }
        }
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
