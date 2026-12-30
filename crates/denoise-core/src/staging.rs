//! Writing a file through a temporary file next to it, so a reader never sees half of it: the one place the model
//! archive and the denoised-picture cache both do it, so they cannot drift apart in how careful it is.
//!
//! The temporary file's name is the destination's name with `.tmp` *appended* (never an extension replaced, so
//! `a.onnx` and `a.json`, or a destination that already ends in `.part`, never share a temporary name and the
//! temporary file is never the destination). Whatever is already under that name (a link planted in the folder
//! would be written through) is removed, never opened, and the new file is created exclusively. The bytes are
//! synced to disk before the rename, so a crash cannot leave a file of the right length with unwritten contents.

use std::io::Write;
use std::path::{Path, PathBuf};

/// The temporary name `dest` is staged under: its own name with `.tmp` appended.
pub fn temp_name(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".tmp");
    dest.with_file_name(name)
}

/// Let `fill` write the new contents of `dest`, then move them into place. On any error the temporary file is
/// removed and `dest` is left as it was.
pub(crate) fn write_through_temp<E: From<std::io::Error>>(
    dest: &Path,
    fill: impl FnOnce(&mut std::io::BufWriter<std::fs::File>) -> Result<(), E>,
) -> Result<(), E> {
    let tmp = temp_name(dest);
    let result = (|| -> Result<(), E> {
        // a new file: an entry already under the name is removed first (a failed removal shows as `create_new` failing)
        let _ = std::fs::remove_file(&tmp);
        let mut out = std::io::BufWriter::new(std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?);
        fill(&mut out)?;
        out.flush()?;
        let file = out.into_inner().map_err(std::io::IntoInnerError::into_error)?;
        lcc_sysmem::sync_file(&file, false)?;
        drop(file);
        std::fs::rename(&tmp, dest)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lc-denoise-staging-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_temporary_name_is_appended_so_no_two_destinations_share_one() {
        let (a, b, part) = (temp_name(Path::new("/x/m.onnx")), temp_name(Path::new("/x/m.json")), temp_name(Path::new("/x/m.onnx.part")));
        assert_eq!(a, Path::new("/x/m.onnx.tmp"));
        assert!(a != b && part != Path::new("/x/m.onnx.part"));
        assert_eq!(part, Path::new("/x/m.onnx.part.tmp"));
    }

    #[test]
    fn a_failed_write_leaves_the_destination_and_no_temporary_file() {
        let d = dir("failed");
        let dest = d.join("model.onnx.part");
        std::fs::write(&dest, b"old").unwrap();
        let r: Result<(), std::io::Error> = write_through_temp(&dest, |w| {
            w.write_all(b"new, but never finished")?;
            Err(std::io::Error::other("boom"))
        });
        assert!(r.is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        assert!(!temp_name(&dest).exists());
        let ok: Result<(), std::io::Error> = write_through_temp(&dest, |w| w.write_all(b"new"));
        assert!(ok.is_ok());
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
        assert!(!temp_name(&dest).exists());
        let _ = std::fs::remove_dir_all(d);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_planted_under_the_temporary_name_is_not_written_through() {
        let d = dir("planted");
        let (dest, victim) = (d.join("model.onnx.part"), d.join("victim"));
        std::fs::write(&victim, b"keep").unwrap();
        std::os::unix::fs::symlink(&victim, temp_name(&dest)).unwrap();
        write_through_temp::<std::io::Error>(&dest, |w| w.write_all(b"new")).unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(d);
    }

    /// A library on an SMB share (issue #1407) refuses the full flush: the denoised picture is still saved.
    #[test]
    fn a_staged_file_is_written_where_the_full_flush_is_refused() {
        let d = dir("smb");
        let dest = d.join("product.bin");
        let _smb = lcc_sysmem::full_sync_unsupported();
        let before = lcc_sysmem::plain_fsyncs_on_this_thread();
        write_through_temp::<std::io::Error>(&dest, |w| w.write_all(b"pixels")).unwrap();
        assert_eq!(lcc_sysmem::plain_fsyncs_on_this_thread() - before, 1);
        assert_eq!(std::fs::read(&dest).unwrap(), b"pixels");
        let _ = std::fs::remove_dir_all(d);
    }
}
