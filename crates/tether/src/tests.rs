use crate::*;

fn l(v: &[(&str, u64)]) -> Listing {
    v.iter().map(|(p, s)| (p.to_string(), lcc_watch::Sig::sized(*s))).collect()
}

/// A listing whose files were written at `modified` (seconds since 1970).
fn written(v: &[(&str, u64)], modified: u64) -> Listing {
    let at = Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(modified));
    v.iter().map(|(p, s)| (p.to_string(), lcc_watch::Sig::new(*s, at))).collect()
}

fn clock(secs: u64) -> std::time::SystemTime {
    std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)
}

#[test]
fn a_shot_is_imported_once_its_size_holds_still() {
    let mut s = StudioSession::new("Shoot", "/in");
    assert!(s.fresh(&l(&[("/in/a.cr3", 100)])).is_empty());
    assert!(s.fresh(&l(&[("/in/a.cr3", 200)])).is_empty());
    assert_eq!(s.fresh(&l(&[("/in/a.cr3", 200), ("/in/b.cr3", 0)])), vec!["/in/a.cr3"]);
    assert!(s.fresh(&l(&[("/in/a.cr3", 200), ("/in/b.cr3", 0)])).is_empty());
    assert_eq!(s.fresh(&l(&[("/in/b.cr3", 5)])), Vec::<String>::new());
    assert_eq!(s.fresh(&l(&[("/in/b.cr3", 5)])), vec!["/in/b.cr3"]);
    assert_eq!(s.taken(), 2);
}

#[test]
fn existing_files_can_be_skipped() {
    let mut s = StudioSession::new("x", "/in");
    s.skip_existing(&l(&[("/in/old.jpg", 9)]));
    s.fresh(&l(&[("/in/old.jpg", 9)]));
    assert!(s.fresh(&l(&[("/in/old.jpg", 9)])).is_empty());
}

#[test]
fn session_file_round_trips_and_damage_is_reported() {
    let d = lcc_testkit::TempDir::new("lcc-tether");
    assert_eq!(StudioSession::load(&d).unwrap(), None);
    let mut s = StudioSession::new("A", "/in");
    s.fresh(&l(&[("/in/a", 1)]));
    StudioSession::save(Some(&s), &d).unwrap();
    assert_eq!(StudioSession::load(&d).unwrap(), Some(s));
    StudioSession::save(None, &d).unwrap();
    assert_eq!(StudioSession::load(&d).unwrap(), None);
    std::fs::write(d.join(FILE), b"[1,").unwrap();
    assert!(StudioSession::load(&d).is_err());
    std::fs::write(d.join("f.jpg"), b"x").unwrap();
    std::fs::write(d.join(".hidden"), b"x").unwrap();
    let names: Vec<String> = list_folder(&d).unwrap().into_iter().map(|(p, _)| p).collect();
    assert!(names.iter().any(|p| p.ends_with("f.jpg")) && !names.iter().any(|p| p.ends_with(".hidden")));
    assert!(list_folder(&d.join("nope")).is_err());
}

#[test]
fn full_disk_save_leaves_no_temp_file() {
    let d = lcc_testkit::TempDir::new("lcc-tether-full");
    let s = StudioSession::new("A", "/w");
    StudioSession::save(Some(&s), &d).unwrap();
    let before = std::fs::read(d.join(FILE)).unwrap();
    let r = crate::write_atomic(&d.join(FILE), b"{\"name\":\"B\",\"folder\":\"/x\"}", &mut |f, b| {
        std::io::Write::write_all(f, &b[..b.len() / 2])?;
        Err(std::io::Error::new(std::io::ErrorKind::StorageFull, "No space left on device"))
    });
    assert!(r.is_err());
    assert_eq!(std::fs::read(d.join(FILE)).unwrap(), before);
    let names: Vec<_> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names.len(), 1, "{names:?}");
}

/// Two scans made back to back don't take a shot written just now, and a shot that stops being
/// written is taken by the first look once it has been quiet for the window.
#[test]
fn a_shot_written_moments_ago_is_not_taken_by_back_to_back_scans() {
    let mut s = StudioSession::new("Shoot", "/in");
    let shot = written(&[("/in/a.cr3", 100)], 1_000);
    assert!(s.fresh_at(&shot, clock(1_000)).is_empty());
    assert!(s.fresh_at(&shot, clock(1_000)).is_empty(), "the same size and time, a moment after the write");
    assert!(s.fresh_at(&shot, clock(1_001)).is_empty(), "still inside the window");
    assert_eq!(s.fresh_at(&shot, clock(1_002)), vec!["/in/a.cr3"], "left alone for the window");
    assert_eq!(s.taken(), 1);
}

/// A shot that is written to again at the same size is not taken while its time keeps changing.
#[test]
fn a_shot_rewritten_at_the_same_size_waits() {
    let mut s = StudioSession::new("Shoot", "/in");
    assert!(s.fresh_at(&written(&[("/in/a.cr3", 100)], 10), clock(100)).is_empty());
    assert!(s.fresh_at(&written(&[("/in/a.cr3", 100)], 20), clock(103)).is_empty(), "same size, new time");
    assert_eq!(s.fresh_at(&written(&[("/in/a.cr3", 100)], 20), clock(106)), vec!["/in/a.cr3"]);
}

/// Shots whose import failed as a whole are offered again; the others stay taken.
#[test]
fn shots_of_a_failed_import_are_offered_again() {
    let mut s = StudioSession::new("Shoot", "/in");
    let both = l(&[("/in/a.cr3", 5), ("/in/b.cr3", 5)]);
    s.fresh(&both);
    assert_eq!(s.fresh(&both).len(), 2);
    assert!(s.fresh(&both).is_empty(), "taken");
    s.retry(&["/in/a.cr3".to_string()]);
    assert_eq!(s.taken(), 1);
    assert!(s.fresh(&both).is_empty(), "first sight again");
    assert_eq!(s.fresh(&both), vec!["/in/a.cr3"], "and again once it holds still");
    s.retry(&["/in/never-seen".to_string()]);
    assert_eq!(s.taken(), 2);
}

/// The hook leaves out what the caller says is hidden, besides dot-prefixed names.
#[test]
fn the_callers_hidden_rule_applies_to_the_folder_listing() {
    let d = lcc_testkit::TempDir::new("lcc-tether-hidden");
    for n in ["a.cr3", "b.cr3", ".c.cr3"] {
        std::fs::write(d.join(n), b"x").unwrap();
    }
    let names = |hide: &str| -> Vec<String> {
        let hide = hide.to_string();
        list_folder_with(&d, move |e| e.file_name().to_string_lossy() == hide)
            .unwrap()
            .into_iter()
            .map(|(p, _)| p.rsplit('/').next().unwrap_or("").to_string())
            .collect()
    };
    assert_eq!(names("none"), ["a.cr3", "b.cr3"]);
    assert_eq!(names("b.cr3"), ["a.cr3"]);
    let sig = list_folder(&d).unwrap()[0].1;
    assert_eq!(sig.size, 1);
    assert!(sig.modified.is_some(), "the listing carries the modification time");
}

/// A session file written before the settle rule was shared (it held a `seen` map) still loads.
#[test]
fn a_session_file_from_before_the_shared_rule_still_loads() {
    let d = lcc_testkit::TempDir::new("lcc-tether-old");
    std::fs::write(d.join(FILE), br#"{"name":"Old","folder":"/in","taken":["/in/a"],"seen":{"/in/b":5}}"#).unwrap();
    let s = StudioSession::load(&d).unwrap().unwrap();
    assert_eq!((s.name.as_str(), s.taken()), ("Old", 1));
    let mut s = s;
    assert!(s.fresh(&l(&[("/in/a", 5)])).is_empty(), "taken stays taken");
}
