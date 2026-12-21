use super::fixtures::{get32, places, set16, set32, zip};
use super::*;

fn crc32(bytes: &[u8]) -> u32 {
    crc32fast::hash(bytes)
}

fn format_err<T: std::fmt::Debug>(r: Result<T, ZipError>) -> String {
    match r {
        Err(ZipError::Format(why)) => why,
        other => panic!("expected a format error, got {other:?}"),
    }
}

fn try_extract(zip: &[u8]) -> Result<Vec<u8>, ZipError> {
    extract_slice(zip, "model.onnx", 1 << 20)
}

fn one() -> (Vec<u8>, usize, usize) {
    let z = zip(&[("m/model.onnx", &[9u8; 600], true)]);
    let (cd, eocd) = places(&z);
    (z, cd, eocd)
}

#[test]
fn a_stored_and_a_deflated_file_come_out_whole() {
    let big: Vec<u8> = (0..200_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let z = zip(&[("m/config.json", b"{}", false), ("m/model.onnx", &big, true), ("m/other.onnx", b"zz", true)]);
    assert_eq!(extract_slice(&z, "model.onnx", 1 << 20).unwrap(), big);
    assert_eq!(extract_slice(&z, "m/config.json", 1 << 20).unwrap(), b"{}");
    // a name must match whole path parts: `del.onnx` is not `model.onnx`
    assert!(matches!(extract_slice(&z, "del.onnx", 1 << 20), Err(ZipError::Missing(_))));
    assert!(matches!(extract_slice(&z, "nothing", 1 << 20), Err(ZipError::Missing(_))));
    // an empty name is no file (a folder entry `x/` ends with the slash a suffix match looks for)
    let with_folder = zip(&[("x/", b"", false), ("x/a", b"a", false)]);
    assert!(matches!(extract_slice(&with_folder, "", 16), Err(ZipError::Missing(_))));
}

/// A zip written by Python's `zipfile` (one stored and one deflated entry), so that the reader and the fixture writer
/// do not share their idea of the format or of the CRC-32.
#[test]
fn a_zip_from_another_writer_is_read() {
    let hex = "504b03041400000000000000215086a6103605000000050000000e000000706b672f726561646d652e74787468656c6c6f504b0304140000000800000021504f26c2970e000000400100000e000000706b672f6d6f64656c2e6f6e6e784b4c4a4e494d4bcf481ca5c9a201504b010214031400000000000000215086a6103605000000050000000e0000000000000000000000800100000000706b672f726561646d652e747874504b01021403140000000800000021504f26c2970e000000400100000e0000000000000000000000800131000000706b672f6d6f64656c2e6f6e6e78504b05060000000002000200780000006b0000000000";
    let z: Vec<u8> = (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect();
    assert_eq!(extract_slice(&z, "readme.txt", 1 << 20).unwrap(), b"hello");
    assert_eq!(extract_slice(&z, "model.onnx", 1 << 20).unwrap(), b"abcdefgh".repeat(40));
    assert_eq!(stored_slice(&z, "pkg/readme.txt").unwrap(), b"hello");
    // and the standard check value of the checksum both ends rely on
    assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
}

/// The size limit is the caller's: at it the file comes out, one under it does not (`>` not `>=`), for the extracted
/// size and for the stored size alike.
#[test]
fn the_size_limit_is_inclusive_and_applies_to_both_sizes() {
    let flat = vec![9u8; 5000];
    let z = zip(&[("model.onnx", &flat, false)]);
    assert_eq!(extract_slice(&z, "model.onnx", 5000).unwrap().len(), 5000);
    assert!(format_err(extract_slice(&z, "model.onnx", 4999)).contains("larger than allowed"));
    assert_eq!(extract_slice(&z, "model.onnx", 5001).unwrap().len(), 5000);
    // deflated and well compressed: the extracted size decides
    let z = zip(&[("model.onnx", &flat, true)]);
    assert_eq!(extract_slice(&z, "model.onnx", 5000).unwrap().len(), 5000);
    assert!(format_err(extract_slice(&z, "model.onnx", 4999)).contains("larger than allowed"));
    // deflated but not compressible: the packed size is larger than the unpacked one, and is not what the limit is for
    let mut x = 0x2545_f491u32;
    let noise: Vec<u8> = (0..3000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 11) as u8
        })
        .collect();
    let z = zip(&[("model.onnx", &noise, true)]);
    let stored = u64::from(get32(&z, places(&z).0 + 20));
    assert!(stored > 3000, "the fixture must not compress ({stored})");
    assert_eq!(extract_slice(&z, "model.onnx", 3000).unwrap().len(), 3000);
    assert!(format_err(extract_slice(&z, "model.onnx", 2999)).contains("larger than allowed (2999 bytes)"));
    // and a deflated empty file is within a limit of nothing
    let empty = zip(&[("e", b"", true), ("s", b"", false)]);
    assert!(extract_slice(&empty, "e", 0).unwrap().is_empty() && extract_slice(&empty, "s", 0).unwrap().is_empty());
}

/// A claimed length is checked against the real file before anything is reserved for it, and the limit the caller passes
/// is the only one.
#[test]
fn no_hidden_cap_and_a_claimed_length_is_checked_against_the_real_file() {
    let mut z = zip(&[("model.onnx", &[7u8; 100], false)]);
    let (cd, _) = places(&z);
    let big = 300 * 1024 * 1024u32;
    set32(&mut z, cd + 20, big);
    set32(&mut z, cd + 24, big);
    let why = format_err(extract_slice(&z, "model.onnx", 1 << 30));
    assert!(why.contains("runs past the end"), "{why}");
    set32(&mut z, cd + 24, big + 1);
    assert!(format_err(extract_slice(&z, "model.onnx", u64::from(big))).contains("larger than allowed"));
}

#[test]
fn damaged_and_hostile_archives_are_errors_not_panics() {
    let z = zip(&[("m/model.onnx", &vec![9u8; 5000], true)]);
    // cut at every length
    for n in 0..z.len() {
        assert!(try_extract(&z[..n]).is_err(), "cut at {n}");
        let _ = stored_slice(&z[..n], "m/model.onnx");
    }
    // one byte changed anywhere, by values that set and clear every bit (flags and the 0xff.. sentinels among them):
    // an error, or (when it falls in an unused field) the right file, never a panic or another file
    for mask in [0x5au8, 0xff, 0x01, 0x80] {
        for at in 0..z.len() {
            let mut bad = z.clone();
            bad[at] ^= mask;
            if let Ok(got) = try_extract(&bad) {
                assert_eq!(got, vec![9u8; 5000], "a changed byte at {at} (^{mask:#x}) gave another file");
            }
        }
    }
    // not a zip at all, and an empty file
    for junk in [Vec::new(), b"PK".to_vec(), vec![0u8; 100_000], b"PK\x05\x06".to_vec()] {
        assert!(try_extract(&junk).is_err());
    }
}

#[test]
fn multi_disk_encrypted_and_zip64_archives_are_refused_by_name() {
    let (z, cd, eocd) = one();
    assert_eq!(try_extract(&z).unwrap().len(), 600);
    for (what, edit, say) in [
        ("this disk is not the first", (eocd + 4, 1u16), "multi-disk"),
        ("the directory starts on another disk", (eocd + 6, 2), "multi-disk"),
        ("not every entry is on this disk", (eocd + 8, 0), "multi-disk"),
        ("the entry starts on another disk", (cd + 34, 1), "multi-disk"),
        ("the entry is encrypted", (cd + 8, 1), "encrypted"),
        ("the entry is strongly encrypted", (cd + 8, 0x40), "encrypted"),
        ("zip64 entry count", (eocd + 10, 0xffff), "zip64"),
    ] {
        let mut bad = z.clone();
        set16(&mut bad, edit.0, edit.1);
        if what.contains("count") {
            set16(&mut bad, eocd + 8, 0xffff);
        }
        let why = format_err(try_extract(&bad));
        assert!(why.contains(say), "{what}: {why}");
    }
    for (what, at) in [("the compressed size", cd + 20), ("the size", cd + 24), ("the local header's offset", cd + 42)] {
        let mut bad = z.clone();
        set32(&mut bad, at, u32::MAX);
        let why = format_err(try_extract(&bad));
        assert!(why.contains("zip64"), "{what}: {why}");
    }
    // the end record's own zip64 markers: the directory's size and offset
    for (what, at) in [("the directory's size", eocd + 12), ("the directory's offset", eocd + 16)] {
        let mut bad = z.clone();
        set32(&mut bad, at, u32::MAX);
        assert!(format_err(try_extract(&bad)).contains("zip64"), "{what}");
    }
    // a file the caller does not ask for may be any of those: only the one asked for is judged
    let mut two = zip(&[("other.bin", b"abc", false), ("model.onnx", &[1u8; 10], false)]);
    let (cd, _) = places(&two);
    set16(&mut two, cd + 8, 1);
    assert_eq!(try_extract(&two).unwrap(), vec![1u8; 10]);
}

#[test]
fn the_end_record_must_end_the_archive_and_a_comment_cannot_stand_in_for_it() {
    let (z, _, eocd) = one();
    // a comment of any length up to 65535 is fine, up to the longest the search reaches
    for len in [0usize, 1, 100, 65535] {
        let mut c = z.clone();
        set16(&mut c, eocd + 20, len as u16);
        c.extend(std::iter::repeat_n(b'c', len));
        assert_eq!(try_extract(&c).unwrap().len(), 600, "a {len}-byte comment");
    }
    // bytes after the record that its comment length does not cover: not an archive
    let mut c = z.clone();
    c.extend_from_slice(b"trailing");
    assert!(format_err(try_extract(&c)).contains("not a zip file"));
    // a comment that holds an end record of its own, followed by more comment: that record does not end the file, so
    // the real one is read
    let mut fake = Vec::new();
    fake.extend_from_slice(&SIG_EOCD.to_le_bytes());
    fake.extend_from_slice(&[0; 16]);
    fake.extend_from_slice(&[0, 0]);
    let mut c = z.clone();
    set16(&mut c, eocd + 20, fake.len() as u16 + 3);
    c.extend_from_slice(&fake);
    c.extend_from_slice(b"abc");
    assert_eq!(try_extract(&c).unwrap().len(), 600);
    // the same record with nothing after it is the last record that ends the file: it lists no files
    let mut c = z[..eocd].to_vec();
    c.extend_from_slice(&fake);
    assert!(matches!(try_extract(&c), Err(ZipError::Missing(_))), "an empty directory has no model");
}

#[test]
fn the_directory_cap_and_the_directory_not_being_where_it_says_are_told_apart() {
    let (z, _, eocd) = one();
    let mut c = z.clone();
    set32(&mut c, eocd + 12, (1 << 20) + 1);
    assert!(format_err(try_extract(&c)).contains("larger than the 1 MiB"));
    let mut c = z.clone();
    set32(&mut c, eocd + 12, z.len() as u32);
    assert!(format_err(try_extract(&c)).contains("not where it says"));
    // exactly at the cap is not the cap's error (it is a directory that is not where it says)
    let mut c = z.clone();
    set32(&mut c, eocd + 12, 1 << 20);
    let why = format_err(try_extract(&c));
    assert!(!why.contains("larger than"), "{why}");
    // the caller's own cap: a directory of 3 files is under a limit of its length and over one byte less
    let three = zip(&[("a", b"1", false), ("b", b"2", false), ("c", b"3", false)]);
    let (cd, eocd) = places(&three);
    let len = (eocd - cd) as u64;
    assert!(read_directory(&mut Cursor::new(&three), len).is_ok());
    assert!(format_err(read_directory(&mut Cursor::new(&three), len - 1)).contains("larger than"));
}

#[test]
fn two_files_of_a_name_or_a_count_that_hides_one_are_refused() {
    let z = zip(&[("a/model.onnx", &[1u8; 50], false), ("model.onnx", &[2u8; 50], false)]);
    assert!(format_err(try_extract(&z)).contains("more than one"));
    let (_, eocd) = places(&z);
    // the count says one entry, the directory holds two
    let mut c = z.clone();
    set16(&mut c, eocd + 8, 1);
    set16(&mut c, eocd + 10, 1);
    assert!(format_err(try_extract(&c)).contains("count"));
    // a name that matches once, beside others that do not
    let ok = zip(&[("model.onnx.bak", &[1u8; 50], false), ("x/model.onnx", &[2u8; 50], false), ("mymodel.onnx", &[3u8; 50], false)]);
    assert_eq!(try_extract(&ok).unwrap(), vec![2u8; 50]);
}

#[test]
fn a_header_that_disagrees_or_an_entry_whose_sizes_do_not_fit_is_damaged() {
    let (z, cd, _) = one();
    // the local header says stored, the directory deflated
    let mut c = z.clone();
    set16(&mut c, 8, 0);
    assert!(format_err(try_extract(&c)).contains("does not agree"));
    // a stored entry whose stored size differs from its size
    let mut c = zip(&[("model.onnx", &[4u8; 100], false)]);
    let (scd, _) = places(&c);
    set32(&mut c, scd + 24, 99);
    assert!(format_err(try_extract(&c)).contains("damaged"));
    // an entry that inflates past the size it claims (the real stream is 600 bytes)
    let mut c = z.clone();
    set32(&mut c, cd + 24, 599);
    assert!(format_err(try_extract(&c)).contains("longer than"));
    // and one that inflates to less
    let mut c = z.clone();
    set32(&mut c, cd + 24, 601);
    assert!(format_err(try_extract(&c)).contains("damaged"));
    // a wrong checksum
    let mut c = z.clone();
    set32(&mut c, cd + 16, 0x1234_5678);
    assert!(format_err(try_extract(&c)).contains("damaged"));
    // a local header offset beyond the file, and one at the very end where no header fits
    for at in [z.len() as u32, z.len() as u32 - 29, 0x7fff_fff0] {
        let mut c = z.clone();
        set32(&mut c, cd + 42, at);
        assert!(format_err(try_extract(&c)).contains("header is not where it says"), "offset {at}");
    }
    // a method that is neither stored nor deflated
    let mut c = z.clone();
    set16(&mut c, cd + 10, 14);
    assert!(format_err(try_extract(&c)).contains("method 14"));
    // a deflate stream cut short inside the entry (its length shrunk to half)
    let mut c = z.clone();
    let packed = get32(&c, cd + 20);
    set32(&mut c, cd + 20, packed / 2);
    assert!(try_extract(&c).is_err());
}

/// A deflated entry that inflates to many times its size is stopped at the size the directory claims, not after it.
#[test]
fn a_deflate_bomb_is_stopped_at_its_claimed_size() {
    let z = zip(&[("model.onnx", &vec![0u8; 8 << 20], true)]);
    let (cd, _) = places(&z);
    assert!(get32(&z, cd + 20) < 20_000, "the bomb is small");
    let mut c = z.clone();
    set32(&mut c, cd + 24, 1000);
    // what is written before the stop is no more than the claimed size plus one block
    let mut f = Cursor::new(&c);
    let dir = read_directory(&mut f, MAX_DIRECTORY).unwrap();
    let mut out = Vec::new();
    let why = format_err(extract_to(&mut f, &dir, dir.find("model.onnx").unwrap(), 8 << 20, &mut out));
    assert!(why.contains("longer than"));
    assert!(out.len() <= 1000, "{} bytes were unpacked for a 1000-byte claim", out.len());
    assert_eq!(extract_slice(&z, "model.onnx", 8 << 20).unwrap().len(), 8 << 20);
}

#[test]
fn a_stored_file_is_borrowed_and_checked_and_a_deflated_one_is_refused() {
    let z = zip(&[("a.tflite", b"hello", false), ("dir/b.bin", b"world!", false), ("c.txt", b"zzzz", true)]);
    assert_eq!(stored_slice(&z, "a.tflite").unwrap(), b"hello");
    assert_eq!(stored_slice(&z, "dir/b.bin").unwrap(), b"world!");
    assert!(matches!(stored_slice(&z, "b.bin"), Err(ZipError::Missing(_))), "the path is the name");
    assert!(matches!(stored_slice(&z, "missing"), Err(ZipError::Missing(_))));
    assert!(format_err(stored_slice(&z, "c.txt")).contains("compressed"));
    // the slice points into the archive (no copy)
    let s = stored_slice(&z, "a.tflite").unwrap();
    let at = s.as_ptr() as usize - z.as_ptr() as usize;
    assert_eq!(&z[at..at + 5], b"hello");
    // a flipped byte of the data is caught by the checksum
    let mut bad = z.clone();
    bad[at] ^= 1;
    assert!(format_err(stored_slice(&bad, "a.tflite")).contains("damaged"));
}

#[test]
fn the_end_record_and_the_directory_can_be_read_in_parts() {
    let z = zip(&[("a", b"1", false), ("b/c", b"22", true)]);
    let tail = &z[z.len() - tail_len(z.len() as u64) as usize..];
    let end = find_end(tail).unwrap();
    assert_eq!(end.entries, 2);
    let (cd, eocd) = places(&z);
    assert_eq!((end.dir_offset as usize, end.dir_size as usize), (cd, eocd - cd));
    let entries = parse_directory(&z[cd..eocd], end.entries).unwrap();
    assert_eq!(entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["a", "b/c"]);
    assert_eq!((entries[0].method, entries[1].method), (0, 8));
    assert_eq!((entries[0].size, entries[1].size), (1, 2));
    assert_eq!(entries[1].crc, crc32(b"22"));
    // a short tail, a count above the records, a count below them, and junk
    assert!(find_end(&tail[..10]).is_err());
    assert!(parse_directory(&z[cd..eocd], 3).is_err());
    assert!(format_err(parse_directory(&z[cd..eocd], 1)).contains("count"));
    assert!(parse_directory(b"not a directory", 1).is_err());
    assert!(parse_directory(&[], 0).unwrap().is_empty());
    assert_eq!(tail_len(10), 10);
    assert_eq!(tail_len(1 << 30), EOCD_SEARCH);
}

/// A name is matched byte for byte or inside folders, as the caller says; two matches are an error either way, and an
/// empty name is no file.
#[test]
fn a_name_is_matched_exactly_or_inside_folders_as_asked() {
    let z = zip(&[("ProfileInfo.json", b"root", false), ("sub/ProfileInfo.json", b"nested", false), ("only/inside.txt", b"in", false)]);
    // exactly: the root file, though a nested one of the same name exists
    assert_eq!(extract_slice_with(&z, "ProfileInfo.json", 100, Matching::Exact).unwrap(), b"root");
    assert_eq!(extract_slice_with(&z, "sub/ProfileInfo.json", 100, Matching::Exact).unwrap(), b"nested");
    assert!(matches!(extract_slice_with(&z, "inside.txt", 100, Matching::Exact), Err(ZipError::Missing(_))));
    assert!(matches!(extract_slice_with(&z, "", 100, Matching::Exact), Err(ZipError::Missing(_))));
    // inside folders: the same name is two files, and is refused
    assert!(format_err(extract_slice_with(&z, "ProfileInfo.json", 100, Matching::InFolders)).contains("more than one"));
    assert_eq!(extract_slice_with(&z, "inside.txt", 100, Matching::InFolders).unwrap(), b"in");
}

/// What the caller's writer refuses is the writer's fault, not the archive's: a full disk is not "could not be read".
#[test]
fn a_writer_that_refuses_the_bytes_is_a_write_error() {
    struct Full;
    impl Write for Full {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("no space left"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let z = zip(&[("a", b"hello", false), ("b", b"hello hello hello", true)]);
    let mut f = Cursor::new(&z);
    let dir = read_directory(&mut f, MAX_DIRECTORY).unwrap();
    for name in ["a", "b"] {
        let e = extract_to(&mut f, &dir, dir.find(name).unwrap(), 100, &mut Full).unwrap_err();
        assert!(matches!(&e, ZipError::Write(w) if w.contains("no space left")), "{e:?}");
        assert!(e.to_string().contains("could not be written") && !e.to_string().contains("read"), "{e}");
        assert_eq!(e.why(), "no space left");
    }
    assert_eq!(ZipError::Missing("x".into()).why(), "x");
}

/// A record inside the comment that claims a comment of its own longer than what is left cannot stand in for the real
/// one (it would shadow the real record, and accept a truncated archive): only a record whose comment ends the file is.
#[test]
fn a_record_in_the_comment_that_claims_more_comment_than_there_is_is_not_the_end_record() {
    let (z, _, eocd) = one();
    let mut fake = Vec::new();
    fake.extend_from_slice(&SIG_EOCD.to_le_bytes());
    fake.extend_from_slice(&[0; 16]);
    fake.extend_from_slice(&0xffffu16.to_le_bytes());
    let mut c = z.clone();
    set16(&mut c, eocd + 20, fake.len() as u16);
    c.extend_from_slice(&fake);
    assert_eq!(try_extract(&c).unwrap().len(), 600, "the real record is read, not the one that overruns the file");
    // and the same with a comment length one past what is there
    let mut fake1 = fake.clone();
    let n = fake1.len();
    fake1[n - 2..].copy_from_slice(&1u16.to_le_bytes());
    let mut c = z.clone();
    set16(&mut c, eocd + 20, fake1.len() as u16);
    c.extend_from_slice(&fake1);
    assert_eq!(try_extract(&c).unwrap().len(), 600);
}

/// The last record's name, extra field or comment must end inside the directory: a record that runs past its end means the
/// directory is not as long as its count says, and is refused.
#[test]
fn a_last_record_that_runs_past_the_end_of_the_directory_is_refused() {
    let (z, cd, _) = one();
    for (what, at) in [("extra field", cd + 30), ("comment", cd + 32)] {
        let mut c = z.clone();
        set16(&mut c, at, 10);
        assert!(format_err(try_extract(&c)).contains("count"), "{what}");
    }
    // the name running past it is a name cut short
    let mut c = z.clone();
    set16(&mut c, cd + 28, 200);
    assert!(try_extract(&c).is_err());
}
