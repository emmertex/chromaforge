//! Shared by the never-crash tests of every container and codec.
#![allow(dead_code)]

use std::path::Path;

use lcc_video::VideoError;

/// The value of a call into the reader, or None for a clean error (a malformed or unsupported
/// file is an error, not a failure). [`VideoError::Internal`] is a FilmCraft call that *panicked*
/// and was caught at this crate's boundary: the file did not crash the app, but the decoder it
/// reached has a bug, and that fails the test (it used to vanish in `let _ =`).
pub fn clean<T>(what: &str, r: Result<T, VideoError>) -> Option<T> {
    match r {
        Ok(v) => Some(v),
        Err(VideoError::Internal(m)) => panic!("{what}: a FilmCraft call panicked (caught as Internal): {m}"),
        Err(_) => None,
    }
}

/// Seeded mutation fuzzing of one clip's bytes ([`lcc_fuzzkit::run`]: the seed, its head prefixes,
/// then structured mutations with a per-input hang watchdog and `LCC_FUZZ_CRASH_DIR` saving of a
/// failing input): each input is written to a scratch file and handed to `check`.
pub fn fuzz_clip(name: &str, seed: &[u8], iterations: usize, mut check: impl FnMut(&Path)) {
    let file = lcc_testkit::TempFile::new(&format!("lcc-video-fuzz-{name}"), name);
    lcc_fuzzkit::run(&format!("video.{name}"), &[seed], iterations, |bytes| {
        std::fs::write(&file, bytes).expect("write the fuzz input");
        check(&file);
    });
}
