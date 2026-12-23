//! Reading a model file only if it is a plain file, and only up to a stated size.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use crate::{Error, Result};

/// Opens `path` for reading if it is a regular file: a named pipe or device would block or never end.
pub(crate) fn open(path: &Path) -> Result<(File, u64)> {
    let fail = |e: &dyn std::fmt::Display| Error::Model(format!("{}: {e}", path.display()));
    let meta = std::fs::metadata(path).map_err(|e| fail(&e))?;
    if !meta.is_file() {
        return Err(fail(&"not a regular file"));
    }
    let file = File::open(path).map_err(|e| fail(&e))?;
    let len = file.metadata().map_err(|e| fail(&e))?.len();
    Ok((file, len))
}

/// The bytes of the regular file `path`, refusing one longer than `max` (also if it grows while being read).
pub(crate) fn read_capped(path: &Path, max: u64) -> Result<Vec<u8>> {
    let (file, len) = open(path)?;
    if len > max {
        return Err(Error::Model(format!("{}: {len} bytes, more than the {max} byte limit", path.display())));
    }
    let mut bytes = Vec::new();
    file.take(max.saturating_add(1)).read_to_end(&mut bytes).map_err(|e| Error::Model(format!("{}: {e}", path.display())))?;
    if bytes.len() as u64 > max {
        return Err(Error::Model(format!("{}: grew past the {max} byte limit while being read", path.display())));
    }
    Ok(bytes)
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
}
