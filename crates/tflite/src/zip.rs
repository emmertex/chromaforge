//! A file out of a zip, as the MediaPipe `.task` bundles hold their models (stored, not compressed): the reading is
//! [`lcc_zipread`], which checks the directory, the local header and the file's CRC-32.

/// The stored file called `name` (exactly, or as the last part of a longer path) in the archive `zip`, borrowed from
/// it; `None` when the archive is damaged, has no such file, has two, or holds it compressed.
pub fn entry<'a>(zip: &'a [u8], name: &str) -> Option<&'a [u8]> {
    lcc_zipread::stored_slice(zip, name, u64::MAX).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcc_zipread::fixtures::{get32, places, set32, zip as build};

    #[test]
    fn finds_stored_entries() {
        let z = build(&[("a.tflite", b"hello", false), ("dir/b.bin", b"world!", false)]);
        assert_eq!(entry(&z, "a.tflite"), Some(&b"hello"[..]));
        assert_eq!(entry(&z, "dir/b.bin"), Some(&b"world!"[..]));
        assert_eq!(entry(&z, "b.bin"), Some(&b"world!"[..]), "a file inside a folder is found by its own name");
        assert_eq!(entry(&z, "missing"), None);
    }

    #[test]
    fn malformed_archives_are_none() {
        let z = build(&[("a.tflite", b"hello", false), ("b", b"x", false)]);
        for n in 0..z.len() {
            let _ = entry(&z[..n], "a.tflite");
            let _ = entry(&z[n..], "b");
        }
        let (cd, eocd) = places(&z);
        let mut bad = z.clone();
        set32(&mut bad, eocd + 16, u32::MAX);
        assert_eq!(entry(&bad, "a.tflite"), None);
        let mut deflated = z.clone();
        deflated[cd + 10] = 8;
        assert_eq!(entry(&deflated, "a.tflite"), None);
        // a compressed file is not borrowed, and a changed byte is caught by the checksum
        assert_eq!(entry(&build(&[("c", b"zzzz", true)]), "c"), None);
        let mut flipped = z.clone();
        let data = get32(&z, cd + 42) as usize + 30 + "a.tflite".len();
        flipped[data] ^= 1;
        assert_eq!(entry(&flipped, "a.tflite"), None);
        assert_eq!(entry(&[], "a"), None);
    }
}
