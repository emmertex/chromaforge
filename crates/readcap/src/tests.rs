use super::*;
use std::io::Write;

struct Dir(std::path::PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("lcc-readcap-{name}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
    fn file(&self, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let p = self.0.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn kind(r: Result<Vec<u8>, ReadError>) -> &'static str {
    match r {
        Ok(_) => "ok",
        Err(ReadError::Io(_)) => "io",
        Err(ReadError::NotAFile) => "not a file",
        Err(ReadError::TooLarge(_)) => "too large",
    }
}

/// A folder listing stops at the cap and says so: exactly the cap is the whole folder, one more is not, and nothing past
/// the cap is looked at.
#[test]
fn a_listing_is_capped_and_says_when_it_stopped() {
    let d = Dir::new("list");
    for i in 0..5 {
        d.file(&format!("f{i}"), b"x");
    }
    let names = |l: &Listing| {
        let mut n: Vec<String> = l.entries.iter().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        n.sort();
        n
    };
    let all = list_dir_capped(&d.0, 5).unwrap();
    assert_eq!((all.entries.len(), all.truncated, all.unreadable), (5, false, 0), "exactly the cap is the whole folder");
    assert_eq!(names(&all), ["f0", "f1", "f2", "f3", "f4"]);
    let some = list_dir_capped(&d.0, 4).unwrap();
    assert_eq!((some.entries.len(), some.truncated), (4, true), "one past the cap");
    let roomy = list_dir_capped(&d.0, 6).unwrap();
    assert_eq!((roomy.entries.len(), roomy.truncated), (5, false));
    let none = list_dir_capped(&d.0, 0).unwrap();
    assert_eq!((none.entries.len(), none.truncated), (0, true), "a cap of nothing looks at nothing and says the folder has entries");
    let empty = Dir::new("list-empty");
    let l = list_dir_capped(&empty.0, 0).unwrap();
    assert_eq!((l.entries.len(), l.truncated), (0, false), "an empty folder is not truncated at any cap");
    // a missing folder and a file are the folder's own errors
    assert_eq!(list_dir_capped(&d.0.join("missing"), 5).unwrap_err().kind(), io::ErrorKind::NotFound);
    assert!(list_dir_capped(&d.file("plain", b"x"), 5).is_err());
}

/// The cap is inclusive: a file of `max` bytes is read, one of `max + 1` is not, and an empty file is a file.
#[test]
fn the_cap_is_inclusive() {
    let d = Dir::new("cap");
    let f = d.file("f", &[7u8; 100]);
    assert_eq!(read(&f, 100).unwrap().len(), 100);
    assert_eq!(read(&f, 101).unwrap().len(), 100);
    assert!(matches!(read(&f, 99), Err(ReadError::TooLarge(100))));
    assert_eq!(kind(read(&f, 0)), "too large");
    let empty = d.file("e", b"");
    assert!(read(&empty, 0).unwrap().is_empty());
    assert!(read_no_follow(&empty, 0).unwrap().is_empty());
}

#[test]
fn a_missing_file_is_an_io_error_naming_not_found_and_a_folder_is_not_a_file() {
    let d = Dir::new("kinds");
    match read(&d.0.join("nope"), 10) {
        Err(ReadError::Io(e)) => assert_eq!(e.kind(), io::ErrorKind::NotFound),
        other => panic!("{other:?}"),
    }
    assert_eq!(kind(read(&d.0, 10)), "not a file");
    assert_eq!(kind(read_no_follow(&d.0, 10)), "not a file");
    assert!(read_prefix(&d.0, 10, Follow::Links).is_err());
}

#[cfg(unix)]
#[test]
fn links_are_followed_only_where_the_caller_says() {
    let d = Dir::new("links");
    let real = d.file("real", b"abc");
    let link = d.0.join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert_eq!(read(&link, 10).unwrap(), b"abc");
    assert_eq!(kind(read_no_follow(&link, 10)), "not a file");
    assert_eq!(read_text(&link, 10, Follow::Links).unwrap(), "abc");
    assert!(read_text(&link, 10, Follow::Never).is_err());
    // a link to a folder, and a dangling one
    let to_dir = d.0.join("to-dir");
    std::os::unix::fs::symlink(&d.0, &to_dir).unwrap();
    assert_eq!(kind(read(&to_dir, 10)), "not a file");
    let dangling = d.0.join("dangling");
    std::os::unix::fs::symlink(d.0.join("gone"), &dangling).unwrap();
    assert_eq!(kind(read(&dangling, 10)), "io");
    assert_eq!(kind(read_no_follow(&dangling, 10)), "not a file");
}

/// A FIFO with no writer would block an open, and a device never ends: both are refused without being opened.
#[cfg(unix)]
#[test]
fn a_fifo_or_a_device_is_refused_without_being_opened() {
    let d = Dir::new("fifo");
    let fifo = d.0.join("pipe");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status().map(|s| s.success()).unwrap_or(false);
    if made {
        assert_eq!(kind(read(&fifo, 10)), "not a file");
        assert_eq!(kind(read_no_follow(&fifo, 10)), "not a file");
        assert!(read_prefix(&fifo, 10, Follow::Links).is_err());
    } else {
        eprintln!("no mkfifo: the FIFO case was not run");
    }
    assert_eq!(kind(read(Path::new("/dev/zero"), 10)), "not a file");
    assert_eq!(kind(read(Path::new("/dev/null"), 10)), "not a file");
}

#[test]
fn text_must_be_utf8_and_a_prefix_is_cut_not_refused() {
    let d = Dir::new("text");
    let ok = d.file("t", "héllo".as_bytes());
    assert_eq!(read_text(&ok, 100, Follow::Links).unwrap(), "héllo");
    let bad = d.file("b", &[0xff, 0xfe, b'a']);
    match read_text(&bad, 100, Follow::Links) {
        Err(ReadError::Io(e)) => assert_eq!(e.kind(), io::ErrorKind::InvalidData),
        other => panic!("{other:?}"),
    }
    assert_eq!(kind(Ok(read_prefix(&bad, 2, Follow::Links).unwrap())), "ok");
    assert_eq!(read_prefix(&bad, 2, Follow::Links).unwrap(), [0xff, 0xfe]);
    assert_eq!(read_prefix(&bad, 3, Follow::Links).unwrap().len(), 3);
    assert_eq!(read_prefix(&bad, 100, Follow::Links).unwrap().len(), 3);
    assert!(read_prefix(&bad, 0, Follow::Links).unwrap().is_empty());
}

/// A handle is read no further than the cap, whatever it goes on to give.
#[test]
fn a_handle_is_read_no_further_than_the_cap() {
    struct Endless;
    impl Read for Endless {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            buf.fill(b'x');
            Ok(buf.len())
        }
    }
    assert_eq!(read_prefix_from(Endless, 1000).unwrap().len(), 1000);
    assert!(read_prefix_from(Endless, 0).unwrap().is_empty());
    let mut v = Vec::new();
    assert_eq!(read_to_end_at_most(&mut &b"abcdef"[..], &mut v, 4).unwrap(), 4);
    assert_eq!(v, b"abcd");
}

/// `open_plain` hands back the caller's own errors for a name that is not a plain file, and the open's errors as they
/// come.
#[test]
fn open_plain_reports_in_the_callers_words() {
    fn refused(p: &Path) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidInput, format!("{} is refused", p.display()))
    }
    fn swapped(p: &Path) -> io::Error {
        io::Error::other(format!("{} swapped", p.display()))
    }
    let d = Dir::new("plain");
    let f = d.file("f", b"x");
    let mut opts = OpenOptions::new();
    opts.read(true);
    assert!(open_plain(&f, &opts, Follow::Never, refused, swapped).is_ok());
    let e = open_plain(&d.0, &opts, Follow::Links, refused, swapped).unwrap_err();
    assert!(e.to_string().contains("is refused"), "{e}");
    let e = open_plain(&d.0.join("missing"), &opts, Follow::Links, refused, swapped).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::NotFound);
    // a file that has grown past the cap by the time it is read is refused by the length it now reports (what a file
    // that grows while it is read, or reports none, does is `read_opened`'s test below)
    let mut w = std::fs::OpenOptions::new().append(true).open(&f).unwrap();
    w.write_all(&[1u8; 50]).unwrap();
    assert!(matches!(read(&f, 50), Err(ReadError::TooLarge(51))));
}

/// The cap policy against a reader that lies about its length: reporting nothing, or less than it holds, does not get past
/// the cap, and a length over the cap is refused without a read.
#[test]
fn the_cap_holds_against_a_reader_that_lies_about_its_length() {
    let data = [9u8; 100];
    let read_all = |out: &mut Vec<u8>, limit: u64| read_to_end_at_most(&mut &data[..], out, limit);
    assert_eq!(read_opened(100, 100, read_all).unwrap().len(), 100);
    assert_eq!(read_opened(0, 100, read_all).unwrap().len(), 100, "a file that reports no length, at the cap");
    assert!(matches!(read_opened(0, 99, read_all), Err(ReadError::TooLarge(100))), "reports none, holds more than the cap");
    assert!(matches!(read_opened(50, 99, read_all), Err(ReadError::TooLarge(100))), "reports less than it holds");
    assert!(matches!(read_opened(101, 100, |_, _| Err(io::Error::other("must not be read"))), Err(ReadError::TooLarge(101))));
    assert!(read_opened(0, 0, |_: &mut Vec<u8>, _| Ok(0)).unwrap().is_empty());
    // what the reader fails with is the caller's error, and a computer that cannot reserve what the file reports is told
    assert!(matches!(read_opened(0, 100, |_, _| Err(io::Error::other("disk gone"))), Err(ReadError::Io(_))));
    match read_opened(u64::MAX / 2, u64::MAX, |_, _| Ok(0)) {
        Err(ReadError::Io(e)) => assert_eq!(e.kind(), io::ErrorKind::OutOfMemory),
        other => panic!("{other:?}"),
    }
}

/// The file opened must be the file looked at where a link is refused, and only a plain file where one is followed: a
/// name swapped for another file between the look and the open is caught for the app's own files.
#[cfg(unix)]
#[test]
fn a_swap_between_the_look_and_the_open_is_caught_where_links_are_refused() {
    let d = Dir::new("swap");
    let (a, b) = (d.file("a", b"1"), d.file("b", b"2"));
    let (ma, mb) = (std::fs::metadata(&a).unwrap(), std::fs::metadata(&b).unwrap());
    assert!(still_the_file(&ma, &ma, Follow::Never), "the same file");
    assert!(!still_the_file(&ma, &mb, Follow::Never), "another file under the name");
    assert!(still_the_file(&ma, &mb, Follow::Links), "a followed link need only be a plain file (mounts differ in inodes)");
    let folder = std::fs::metadata(&d.0).unwrap();
    assert!(!still_the_file(&ma, &folder, Follow::Links) && !still_the_file(&ma, &folder, Follow::Never), "never a folder");
}

#[test]
fn a_read_error_becomes_an_io_error_that_keeps_the_os_error_and_names_the_other_two() {
    let os = io::Error::from(ReadError::Io(io::Error::from(io::ErrorKind::NotFound)));
    assert_eq!(os.kind(), io::ErrorKind::NotFound, "the OS error passes through unchanged");
    let not_a_file = io::Error::from(ReadError::NotAFile);
    assert_eq!((not_a_file.kind(), not_a_file.to_string().as_str()), (io::ErrorKind::InvalidInput, "not a regular file"));
    let large = io::Error::from(ReadError::TooLarge(7));
    assert_eq!((large.kind(), large.to_string().as_str()), (io::ErrorKind::InvalidInput, "7 bytes is too large"));
}
