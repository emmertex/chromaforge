//! Reading a model file only if it is a plain file, and only up to a stated size.
//!
//! A thin adapter over [`lcc_readcap`], the one implementation of "open a plain file / read it up to a cap" (the regular-file
//! check, the device-and-inode re-check after the open, the `max + 1` read): it only words its errors as this crate's
//! [`Error::Model`]. A link is followed (a model folder may be a Hugging Face cache, whose files are links).

use std::path::Path;

use lcc_readcap::ReadError;

use crate::{Error, Result};

/// This crate's error for a failed read of `path`; `max` is the cap in force, if any.
fn model_error(path: &Path, max: Option<u64>, e: ReadError) -> Error {
    let what = match (e, max) {
        (ReadError::TooLarge(n), Some(max)) => format!("{n} bytes, more than the {max} byte limit"),
        (e, _) => e.to_string(),
    };
    Error::Model(format!("{}: {what}", path.display()))
}

/// Opens `path` for reading if it is a regular file: a named pipe or device would block or never end. (Only the checkpoint
/// reader, which is not in the web build, opens a file this way.)
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn open(path: &Path) -> Result<(std::fs::File, u64)> {
    lcc_readcap::open_read(path, lcc_readcap::Follow::Links).map_err(|e| model_error(path, None, e))
}

/// The bytes of the regular file `path`, refusing one longer than `max` (also if it grows while being read).
pub(crate) fn read_capped(path: &Path, max: u64) -> Result<Vec<u8>> {
    lcc_readcap::read(path, max).map_err(|e| model_error(path, Some(max), e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_capped_stops_at_the_cap() {
        let p = std::env::temp_dir().join(format!("lc-weights-cap-{}.txt", std::process::id()));
        std::fs::write(&p, [b'x'; 10]).unwrap();
        assert_eq!(read_capped(&p, 10).unwrap().len(), 10);
        assert_eq!(read_capped(&p, 11).unwrap().len(), 10);
        assert!(read_capped(&p, 9).unwrap_err().to_string().contains("more than the 9 byte limit"));
        assert!(read_capped(&p.with_extension("missing"), 9).is_err());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_folder_is_not_read_as_a_file() {
        let d = std::env::temp_dir().join(format!("lc-plain-dir-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert!(read_capped(&d, 100).unwrap_err().to_string().contains("not a regular file"));
        assert!(open(&d).err().unwrap().to_string().contains("not a regular file"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_fifo_is_refused_not_waited_for() {
        let dir = lcc_testkit::TempDir::new("plain-file-fifo");
        let fifo = dir.join("model.safetensors");
        if !lcc_testkit::make_fifo(&fifo) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let f = fifo.clone();
        let got = lcc_testkit::within(10, move || read_capped(&f, 100).err().map(|e| e.to_string())).expect("a FIFO must not be opened");
        assert!(got.is_some_and(|e| e.contains("not a regular file")));
        let got = lcc_testkit::within(10, move || open(&fifo).err().map(|e| e.to_string())).expect("a FIFO must not be opened");
        assert!(got.is_some_and(|e| e.contains("not a regular file")));
    }
}
