//! The lens folder and its files are read as plain files up to a size, and a folder past the limits says so.

use super::*;
use lcc_testkit::TempDir;

const EMPTY_DB: &str = "<lensdatabase version=\"1\"></lensdatabase>";

fn folder_of(name: &str, files: usize) -> TempDir {
    let dir = TempDir::new(name);
    for k in 0..files {
        std::fs::write(dir.join(format!("f{k:03}.xml")), EMPTY_DB).unwrap();
    }
    dir
}

fn rows_about_the_folder(errors: &[(String, Error)], dir: &Path) -> Vec<String> {
    errors.iter().filter(|(name, _)| *name == dir.display().to_string()).map(|(_, e)| e.to_string()).collect()
}

#[test]
fn a_folder_at_the_entry_limit_says_nothing_and_one_past_it_says_so() {
    let dir = folder_of("lensdb-limit-entries", 4);
    for (limit, rows) in [(5, 0), (4, 0), (3, 1)] {
        let (_, errors) = LensDb::load_dir_within(&dir, limit, 100).unwrap();
        assert_eq!(rows_about_the_folder(&errors, &dir).len(), rows, "entry limit {limit} over 4 entries");
    }
    let (_, errors) = LensDb::load_dir_within(&dir, 3, 100).unwrap();
    assert!(rows_about_the_folder(&errors, &dir)[0].contains("more than 3 entries"), "{errors:?}");
}

#[test]
fn a_folder_with_more_files_than_the_file_limit_names_how_many_were_read() {
    let dir = folder_of("lensdb-limit-files", 4);
    for (limit, rows) in [(5, 0), (4, 0), (3, 1)] {
        let (_, errors) = LensDb::load_dir_within(&dir, 100, limit).unwrap();
        assert_eq!(rows_about_the_folder(&errors, &dir).len(), rows, "file limit {limit} over 4 files");
    }
    let (_, errors) = LensDb::load_dir_within(&dir, 100, 3).unwrap();
    assert!(rows_about_the_folder(&errors, &dir)[0].contains("4 files, of which only the first 3"), "{errors:?}");
}

#[test]
fn non_xml_entries_count_toward_the_entry_limit_not_the_file_limit() {
    let dir = folder_of("lensdb-limit-mixed", 2);
    for k in 0..3 {
        std::fs::write(dir.join(format!("n{k}.txt")), "x").unwrap();
    }
    let (_, errors) = LensDb::load_dir_within(&dir, 100, 2).unwrap();
    assert!(rows_about_the_folder(&errors, &dir).is_empty(), "two xml files under a file limit of two: {errors:?}");
    let (_, errors) = LensDb::load_dir_within(&dir, 4, 100).unwrap();
    assert_eq!(rows_about_the_folder(&errors, &dir).len(), 1, "five entries over an entry limit of four: {errors:?}");
}

#[test]
fn a_fifo_named_for_a_lens_file_is_an_error_row_and_is_not_opened() {
    let dir = folder_of("lensdb-fifo", 1);
    let fifo = dir.join("pipe.xml");
    if !lcc_testkit::make_fifo(&fifo) {
        lcc_testkit::skip!(System, "mkfifo is not available");
        return;
    }
    let path = dir.to_path_buf();
    let (db, errors) = lcc_testkit::within(10, move || LensDb::load_dir(&path)).expect("a FIFO must not be opened").unwrap();
    assert!(db.lenses.is_empty());
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].0.ends_with("pipe.xml") && errors[0].1.to_string().contains("not a regular file"), "{errors:?}");
}

#[test]
fn a_file_past_the_size_limit_is_refused_and_one_at_it_is_read() {
    let dir = TempDir::new("lensdb-size");
    let mut at = EMPTY_DB.to_string();
    at.push_str(&" ".repeat(MAX_FILE_BYTES as usize - at.len()));
    assert_eq!(at.len() as u64, MAX_FILE_BYTES);
    std::fs::write(dir.join("at.xml"), &at).unwrap();
    std::fs::write(dir.join("over.xml"), format!("{at} ")).unwrap();
    assert!(read_capped(&dir.join("at.xml")).is_ok());
    assert_eq!(read_capped(&dir.join("over.xml")).unwrap_err(), Error::TooLarge);
}
