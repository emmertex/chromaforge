//! A member of a control-surface profile archive (`.lp5` and the like): the reading is [`lcc_zipread`].

pub const MAX_ARCHIVE: usize = 16 * 1024 * 1024;
pub const MAX_MEMBER: usize = 8 * 1024 * 1024;

/// The file called `name` (exactly, or inside folders) of the archive, at most [`MAX_MEMBER`] bytes unpacked.
pub fn read_member(archive: &[u8], name: &str) -> Result<Vec<u8>, String> {
    if archive.len() > MAX_ARCHIVE {
        return Err("the file is too large to be a Logi profile".into());
    }
    // (the layout of a profile archive is fixed: the member is the path, not a file of that name somewhere inside)
    lcc_zipread::extract_slice_with(archive, name, MAX_MEMBER as u64, lcc_zipread::Matching::Exact).map_err(|e| match e {
        lcc_zipread::ZipError::Missing(_) => format!("{name} is not in the file"),
        e => format!("{name}: {}", e.why()),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn make_zip(files: &[(&str, &[u8], bool)]) -> Vec<u8> {
        lcc_zipread::fixtures::zip(files)
    }

    #[test]
    fn reads_stored_and_deflated_members() {
        let z = make_zip(&[("a.txt", b"hello", false), ("dir/ProfileInfo.json", b"{\"x\": 1}", true)]);
        assert_eq!(read_member(&z, "a.txt").unwrap(), b"hello");
        assert_eq!(read_member(&z, "dir/ProfileInfo.json").unwrap(), b"{\"x\": 1}");
        assert!(read_member(&z, "missing").unwrap_err().contains("not in the file"));
    }

    #[test]
    fn junk_and_truncation_are_errors_not_panics() {
        let z = make_zip(&[("ProfileInfo.json", b"{}", true)]);
        assert!(read_member(b"", "x").is_err());
        assert!(read_member(b"PK\x05\x06", "x").is_err());
        for cut in 0..z.len() {
            let _ = read_member(&z[..cut], "ProfileInfo.json");
        }
        let mut bad = z.clone();
        let n = bad.len();
        bad[n - 6..n - 2].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(read_member(&bad, "ProfileInfo.json").is_err());
        let mut flip = z;
        for i in 0..flip.len() {
            flip[i] ^= 0xA5;
            let _ = read_member(&flip, "ProfileInfo.json");
            flip[i] ^= 0xA5;
        }
    }
}
