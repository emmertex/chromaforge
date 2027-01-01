use super::*;

/// Little-endian TIFF with 1 IFD: single strip of `len` bytes at offset 64.
fn tiff(len: u32) -> Vec<u8> {
    let mut b = vec![0u8; 64];
    b[0..2].copy_from_slice(b"II");
    b[2..4].copy_from_slice(&42u16.to_le_bytes());
    b[4..8].copy_from_slice(&8u32.to_le_bytes());
    b[8..10].copy_from_slice(&2u16.to_le_bytes());
    let entry = |b: &mut Vec<u8>, at: usize, tag: u16, v: u32| {
        b[at..at + 2].copy_from_slice(&tag.to_le_bytes());
        b[at + 2..at + 4].copy_from_slice(&4u16.to_le_bytes());
        b[at + 4..at + 8].copy_from_slice(&1u32.to_le_bytes());
        b[at + 8..at + 12].copy_from_slice(&v.to_le_bytes());
    };
    entry(&mut b, 10, 0x0111, 64);
    entry(&mut b, 22, 0x0117, len);
    b.extend(std::iter::repeat_n(7u8, len as usize));
    b
}

#[test]
fn a_complete_raw_is_not_flagged_and_a_truncated_one_is() {
    let b = tiff(1000);
    assert!(declared_end(&b).is_some());
    assert!(!declared_end_past(&b, b.len() as u64));
    let head = &b[..500];
    assert!(declared_end_past(head, head.len() as u64), "a truncated raw is still being written");
}

/// Panasonic RW2 with 0xFFFFFFFF strip offset uses tag 0x0118 for real offset.
#[test]
fn a_panasonic_raw_with_a_placeholder_strip_offset_is_complete() {
    let mut b = vec![0u8; 64];
    b[0..2].copy_from_slice(b"II");
    b[2..4].copy_from_slice(&0x55u16.to_le_bytes());
    b[4..8].copy_from_slice(&8u32.to_le_bytes());
    b[8..10].copy_from_slice(&3u16.to_le_bytes());
    let entry = |b: &mut Vec<u8>, at: usize, tag: u16, v: u32| {
        b[at..at + 2].copy_from_slice(&tag.to_le_bytes());
        b[at + 2..at + 4].copy_from_slice(&4u16.to_le_bytes());
        b[at + 4..at + 8].copy_from_slice(&1u32.to_le_bytes());
        b[at + 8..at + 12].copy_from_slice(&v.to_le_bytes());
    };
    entry(&mut b, 10, 0x0111, u32::MAX);
    entry(&mut b, 22, 0x0117, 1000);
    entry(&mut b, 34, 0x0118, 64);
    b.extend(std::iter::repeat_n(7u8, 1000));
    assert_eq!(declared_end(&b), Some(1064));
    assert!(!declared_end_past(&b, b.len() as u64));
    assert!(declared_end_past(&b[..500], 500));
    // plain TIFF: 0x0118 is MinSampleValue, not an offset
    b[2..4].copy_from_slice(&42u16.to_le_bytes());
    assert_eq!(declared_end(&b), None);
}

#[test]
fn an_impossible_strip_end_never_marks_a_file_as_being_copied() {
    for (offset, count) in [(u32::MAX, 1000), (0xFFFF_FF00, 0x1000), (64, u32::MAX)] {
        let mut b = tiff(100);
        b[18..22].copy_from_slice(&offset.to_le_bytes());
        b[30..34].copy_from_slice(&count.to_le_bytes());
        assert_eq!(declared_end(&b), None, "offset {offset:#x}, count {count:#x}");
        assert!(!declared_end_past(&b, b.len() as u64));
    }
}

#[test]
fn hostile_headers_never_panic() {
    let base = tiff(16);
    let mut cases: Vec<Vec<u8>> = vec![vec![], b"II".to_vec(), b"MM\0*".to_vec(), b"II*\0\xff\xff\xff\xff".to_vec()];
    // single-byte corruptions + truncations
    for i in 0..base.len() {
        for v in [0u8, 0xff, 0x80] {
            let mut c = base.clone();
            c[i] = v;
            cases.push(c);
        }
        cases.push(base[..i].to_vec());
    }
    // self-looping IFD + huge value count
    let mut looped = base.clone();
    looped[34..38].copy_from_slice(&8u32.to_le_bytes());
    cases.push(looped);
    let mut huge = base.clone();
    huge[14..18].copy_from_slice(&u32::MAX.to_le_bytes());
    cases.push(huge);
    for c in &cases {
        let _ = declared_end_past(c, c.len() as u64);
    }
}

#[test]
fn temporary_names_are_skipped() {
    for n in [".IMG_0001.NEF.a1B2c3", "IMG_0001.NEF.part", "x.crdownload", "~$a.tif"] {
        assert!(temp_name(Path::new(n)), "{n}");
        assert!(still_being_written(Path::new(n)), "{n}");
    }
    assert!(!temp_name(Path::new("IMG_0001.NEF")));
}

#[test]
fn a_closed_file_is_not_being_written() {
    let dir = std::env::temp_dir().join(format!("incoming-closed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("a.nef");
    std::fs::write(&f, b"x").unwrap();
    assert!(!still_being_written(&f));
    assert!(!still_being_written(&dir.join("missing.nef")));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Windows detects open writers on local disks; macOS/BSD only on network shares.
#[cfg(windows)]
#[test]
fn an_open_writer_is_seen() {
    use std::io::Write;
    let dir = std::env::temp_dir().join(format!("incoming-open-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("a.nef");
    let mut w = std::fs::File::create(&f).unwrap();
    w.write_all(b"partial").unwrap();
    assert!(writer_active(&f));
    drop(w);
    assert!(!writer_active(&f));
    std::fs::remove_dir_all(&dir).unwrap();
}

// --- boundaries (#199) and the SubIFD queue bound (#013) ---

/// A little-endian classic TIFF: header, then the given IFDs (each a list of (tag, type, count,
/// value-or-offset) entries) laid out back to back from byte 8, chained by their next pointers,
/// then `tail` bytes of payload starting at the returned offset.
fn chain(ifds: &[Vec<(u16, u16, u32, u32)>], tail: &[u8]) -> (Vec<u8>, usize) {
    let mut b = vec![0u8; 8];
    b[0..2].copy_from_slice(b"II");
    b[2..4].copy_from_slice(&42u16.to_le_bytes());
    b[4..8].copy_from_slice(&8u32.to_le_bytes());
    let sizes: Vec<usize> = ifds.iter().map(|e| 2 + 12 * e.len() + 4).collect();
    let tail_at = 8 + sizes.iter().sum::<usize>();
    let mut at = 8;
    for (i, entries) in ifds.iter().enumerate() {
        b.extend((entries.len() as u16).to_le_bytes());
        for (tag, ty, count, v) in entries {
            b.extend(tag.to_le_bytes());
            b.extend(ty.to_le_bytes());
            b.extend(count.to_le_bytes());
            b.extend(v.to_le_bytes());
        }
        at += sizes[i];
        b.extend((if i + 1 < ifds.len() { at as u32 } else { 0 }).to_le_bytes());
    }
    b.extend_from_slice(tail);
    (b, tail_at)
}

fn strip(offset: u32, count: u32) -> Vec<(u16, u16, u32, u32)> {
    vec![(0x0111, 4, 1, offset), (0x0117, 4, 1, count)]
}

fn filler() -> Vec<(u16, u16, u32, u32)> {
    vec![(0x0100, 4, 1, 1), (0x0101, 4, 1, 1)]
}

#[test]
fn a_file_one_byte_short_of_its_declared_end_is_incomplete() {
    let b = tiff(1000);
    let end = declared_end(&b).unwrap();
    assert_eq!(end, b.len() as u64);
    assert!(declared_end_past(&b, end - 1));
    assert!(!declared_end_past(&b, end));
    assert!(!declared_end_past(&b, end + 1));
}

#[test]
fn the_four_gib_classic_limit_is_inclusive() {
    // end == 2^32 is a real end; one more byte is an impossible one and never means "being copied"
    let (b, _) = chain(&[strip(64, u32::MAX - 63)], &[]);
    assert_eq!(declared_end(&b), Some(1 << 32));
    let (b, _) = chain(&[strip(64, u32::MAX - 62)], &[]);
    assert_eq!(declared_end(&b), None);
}

#[test]
fn only_the_first_64_ifds_are_read() {
    let ifds = |target: usize| -> Vec<Vec<(u16, u16, u32, u32)>> { (0..70).map(|i| if i == target { strip(0, 9999) } else { filler() }).collect() };
    let (b, _) = chain(&ifds(63), &[]);
    assert_eq!(declared_end(&b), Some(9999), "the 64th IFD is read");
    let (b, _) = chain(&ifds(64), &[]);
    assert_eq!(declared_end(&b), None, "the 65th is not");
}

#[test]
fn only_the_first_512_entries_of_an_ifd_are_read() {
    let ifd = |at: usize| -> Vec<(u16, u16, u32, u32)> {
        let mut e: Vec<_> = (0..513).map(|_| (0x0100, 4, 1, 1)).collect();
        e[at] = (0x0111, 4, 1, 0);
        e[at + 1] = (0x0117, 4, 1, 77);
        e
    };
    let (b, _) = chain(&[ifd(510)], &[]);
    assert_eq!(declared_end(&b), Some(77), "entry 512 is read");
    let (b, _) = chain(&[ifd(511)], &[]);
    assert_eq!(declared_end(&b), None, "entry 513 is not");
}

#[test]
fn only_the_first_65536_values_of_an_entry_are_read() {
    let build = |k: usize| -> Vec<u8> {
        let n = 65537usize;
        let mut payload = vec![0u8; n * 4 * 2];
        let (offs, counts) = payload.split_at_mut(n * 4);
        offs[k * 4..k * 4 + 4].copy_from_slice(&100u32.to_le_bytes());
        counts[k * 4..k * 4 + 4].copy_from_slice(&50u32.to_le_bytes());
        // the entries need the payload's final position: one IFD of two entries, 8 + 2 + 24 + 4
        let at = 8 + 2 + 24 + 4;
        let (b, _) = chain(&[vec![(0x0111, 4, n as u32, at as u32), (0x0117, 4, n as u32, (at + n * 4) as u32)]], &payload);
        b
    };
    assert_eq!(declared_end(&build(65535)), Some(150), "value 65536 is read");
    assert_eq!(declared_end(&build(65536)), Some(0), "value 65537 is not");
}

#[test]
fn a_subifd_list_cannot_grow_the_work_queue_past_the_ifd_limit() {
    // 64 reachable IFDs, each listing 512 SubIFD entries that point at one 64Ki-value array
    const N: u32 = 65536;
    let ifd_len = 2 + 12 * 512 + 4;
    let array_at = 8 + 64 * ifd_len;
    let ifd = || -> Vec<(u16, u16, u32, u32)> { (0..512).map(|_| (0x014a, 4, N, array_at as u32)).collect() };
    let ifds: Vec<_> = (0..64).map(|_| ifd()).collect();
    let (b, at) = chain(&ifds, &vec![0u8; N as usize * 4]);
    assert_eq!(at, array_at);
    let started = std::time::Instant::now();
    let (end, peak) = declared_end_walk(&b);
    assert_eq!(end, None);
    assert!(peak <= 2 * 64, "queue peaked at {peak}");
    assert!(started.elapsed() < std::time::Duration::from_secs(5), "the walk is bounded in time too");
}

#[test]
fn the_declared_count_not_the_capped_one_decides_inline_or_offset() {
    // three SHORT values do not fit in the 4 value bytes, so they live at the offset: the capped
    // read of one value (the Panasonic data offset) must still come from there
    let mut b = vec![0u8; 8];
    b[0..2].copy_from_slice(b"II");
    b[2..4].copy_from_slice(&0x55u16.to_le_bytes());
    b[4..8].copy_from_slice(&8u32.to_le_bytes());
    let mut entries = vec![(0x0111u16, 4u16, 1u32, u32::MAX), (0x0117, 4, 1, 1000), (0x0118, 3, 3, 8 + 2 + 48 + 4)];
    entries.push((0x0100, 4, 1, 1));
    b.extend((entries.len() as u16).to_le_bytes());
    for (t, ty, c, v) in &entries {
        b.extend(t.to_le_bytes());
        b.extend(ty.to_le_bytes());
        b.extend(c.to_le_bytes());
        b.extend(v.to_le_bytes());
    }
    b.extend(0u32.to_le_bytes());
    assert_eq!(b.len(), 8 + 2 + 48 + 4);
    // the 3 SHORTs, at the offset above: the first is the real data offset 64
    b.extend([64, 0, 0, 0, 0, 0]);
    assert_eq!(declared_end(&b), Some(1064));
}

#[test]
fn a_modification_time_settles_after_exactly_ten_minutes() {
    use std::time::{Duration, SystemTime};
    let now = SystemTime::now();
    assert_eq!(SETTLE, Duration::from_secs(600));
    assert!(modified_recently(now, now));
    assert!(modified_recently(now, now - (SETTLE - Duration::from_secs(1))), "just under");
    assert!(!modified_recently(now, now - SETTLE), "exactly SETTLE old is settled");
    assert!(!modified_recently(now, now - (SETTLE + Duration::from_secs(1))), "just over");
    // a clock-skewed NAS stamps files in the future: not settled
    assert!(modified_recently(now, now + Duration::from_secs(3600)));
}

#[test]
fn an_unreadable_modification_time_is_not_recent() {
    let dir = std::env::temp_dir().join(format!("incoming-mtime-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("a.nef");
    std::fs::write(&f, b"x").unwrap();
    assert!(recently_modified(&f), "a file written just now");
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    std::fs::File::options().write(true).open(&f).unwrap().set_modified(old).unwrap();
    assert!(!recently_modified(&f), "an hour old");
    assert!(!recently_modified(&dir.join("missing.nef")), "no metadata: not recent");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Little-endian BigTIFF with one IFD: a single strip of `len` bytes at offset 128, its offset a LONG8 and its length a
/// LONG.
fn big_tiff(len: u32) -> Vec<u8> {
    let mut b = vec![0u8; 128];
    b[0..2].copy_from_slice(b"II");
    b[2..4].copy_from_slice(&43u16.to_le_bytes());
    b[4..6].copy_from_slice(&8u16.to_le_bytes());
    b[8..16].copy_from_slice(&16u64.to_le_bytes());
    b[16..24].copy_from_slice(&2u64.to_le_bytes());
    let mut entry = |at: usize, tag: u16, ty: u16, v: u64| {
        b[at..at + 2].copy_from_slice(&tag.to_le_bytes());
        b[at + 2..at + 4].copy_from_slice(&ty.to_le_bytes());
        b[at + 4..at + 12].copy_from_slice(&1u64.to_le_bytes());
        b[at + 12..at + 20].copy_from_slice(&v.to_le_bytes());
    };
    entry(24, 0x0111, 16, 128);
    entry(44, 0x0117, 4, u64::from(len));
    b.extend(std::iter::repeat_n(7u8, len as usize));
    b
}

#[test]
fn a_truncated_bigtiff_is_still_being_written() {
    let b = big_tiff(1000);
    assert_eq!(declared_end(&b), Some(1128));
    assert!(!declared_end_past(&b, b.len() as u64));
    assert!(declared_end_past(&b[..500], 500));
}

#[test]
fn a_hostile_bigtiff_is_neither_a_panic_nor_being_written() {
    let b = big_tiff(100);
    // cut anywhere
    for cut in 0..b.len() {
        let _ = declared_end(&b[..cut]);
    }
    // an offset size that is not 8
    let mut wrong = b.clone();
    wrong[4] = 4;
    assert_eq!(declared_end(&wrong), None);
    // offsets and counts at the top of the range: the first IFD, the entry count, a value count and a strip offset
    for at in [8, 16, 28, 36] {
        let mut hostile = b.clone();
        hostile[at..at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(!declared_end_past(&hostile, hostile.len() as u64), "bytes at {at}");
    }
}
