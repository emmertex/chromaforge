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
    assert!(list_folder_with(&d.join("nope"), |_, _| false).is_err(), "a folder that can't be read is an error, not an empty listing");
}

/// A session file in a library on an SMB share (issue #1407), where the full flush is refused.
#[test]
fn the_session_file_is_saved_where_the_full_flush_is_refused() {
    let d = lcc_testkit::TempDir::new("lcc-tether-smb-session");
    let s = StudioSession::new("A", "/w");
    let _smb = lcc_sysmem::full_sync_unsupported();
    let before = lcc_sysmem::plain_fsyncs_on_this_thread();
    StudioSession::save(Some(&s), &d).unwrap();
    assert_eq!(lcc_sysmem::plain_fsyncs_on_this_thread() - before, 1);
    assert_eq!(StudioSession::load(&d).unwrap(), Some(s));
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
    assert!(s.retry(&["/in/a.cr3".to_string()]).is_empty());
    assert_eq!(s.taken(), 1);
    assert!(s.fresh(&both).is_empty(), "first sight again");
    assert_eq!(s.fresh(&both), vec!["/in/a.cr3"], "and again once it holds still");
    assert!(s.retry(&["/in/never-seen".to_string()]).is_empty());
    assert_eq!(s.taken(), 2);
}

/// The file's name, whichever separator the platform's paths use.
fn name_of(p: &str) -> String {
    std::path::Path::new(p).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
}

/// The listing is the caller's hidden rule over the folder's regular files (the crate has no rule
/// of its own: a dot name is the caller's to hide), and carries each file's size and time.
#[test]
fn the_callers_hidden_rule_applies_to_the_folder_listing() {
    let d = lcc_testkit::TempDir::new("lcc-tether-hidden");
    for n in ["a.cr3", "b.cr3", ".c.cr3"] {
        std::fs::write(d.join(n), b"xy").unwrap();
    }
    std::fs::create_dir(d.join("folder.cr3")).unwrap();
    let names = |hide: &str| -> Vec<String> {
        let hide = hide.to_string();
        list_folder_with(&d, move |e, _| e.file_name().to_string_lossy() == hide).unwrap().into_iter().map(|(p, _)| name_of(&p)).collect()
    };
    assert_eq!(names("none"), [".c.cr3", "a.cr3", "b.cr3"], "no rule of its own, and a folder is not a shot");
    assert_eq!(names("b.cr3"), [".c.cr3", "a.cr3"]);
    assert_eq!(names(".c.cr3"), ["a.cr3", "b.cr3"]);
    // the rule is given the file's own metadata (no second look at the file system)
    let by_size: Vec<String> = list_folder_with(&d, |_, m| m.len() == 2).unwrap().into_iter().map(|(p, _)| p).collect();
    assert!(by_size.is_empty());
    let sig = list_folder_with(&d, |_, _| false).unwrap()[0].1;
    assert_eq!(sig.size, 2);
    assert!(sig.modified.is_some(), "the listing carries the modification time");
}

/// The listing is in path order, whatever order the file system returns the names in (many files,
/// created backwards, so a listing that kept the directory's order would show it).
#[test]
fn the_folder_listing_is_sorted() {
    let d = lcc_testkit::TempDir::new("lcc-tether-sorted");
    let want: Vec<String> = (0..40).map(|i| format!("img{i:02}.cr3")).collect();
    for n in want.iter().rev() {
        std::fs::write(d.join(n), b"x").unwrap();
    }
    let got: Vec<String> = list_folder_with(&d, |_, _| false).unwrap().into_iter().map(|(p, _)| name_of(&p)).collect();
    assert_eq!(got, want);
}

/// A shot whose import didn't run is offered again after the wait; one that keeps failing is given
/// up on at `MAX_ATTEMPTS` (just below, at, above), stays taken and is said once; a shot the session
/// never took is not its to retry.
#[test]
fn a_shot_that_keeps_failing_is_given_up_on() {
    let mut s = StudioSession::new("Shoot", "/in");
    let shot = l(&[("/in/a.cr3", 5)]);
    let path = vec!["/in/a.cr3".to_string()];
    assert!(s.retry_at(&["/in/never-seen".to_string()], clock(1)).is_empty(), "not taken: nothing to retry");
    assert_eq!(s.attempts("/in/never-seen"), 0);
    // each round is a long time after the last (every wait is over): seen afresh, settled, taken, failed
    let mut now = clock(1_000_000);
    for tries in 1..lcc_watch::MAX_ATTEMPTS {
        s.fresh_at(&shot, now);
        assert_eq!(s.fresh_at(&shot, now), path, "taken (try {tries})");
        assert!(s.retry_at(&path, now).is_empty(), "failure {tries} is retried");
        assert_eq!(s.taken(), 0);
        now += std::time::Duration::from_secs(10_000);
    }
    assert_eq!(s.attempts("/in/a.cr3"), lcc_watch::MAX_ATTEMPTS - 1, "just below the bound");
    s.fresh_at(&shot, now);
    assert_eq!(s.fresh_at(&shot, now), path);
    assert_eq!(s.retry_at(&path, now), path, "the last failure gives up and says so");
    assert_eq!(s.taken(), 1, "and the shot stays taken");
    let later = now + std::time::Duration::from_secs(10_000_000);
    assert!(s.fresh_at(&shot, later).is_empty() && s.fresh_at(&shot, later).is_empty(), "never offered again");
    assert_eq!(s.retry_at(&path, now), path, "above the bound: still given up");
    // a shot that got in starts over
    s.done(&path);
    assert_eq!(s.attempts("/in/a.cr3"), 0);
}

/// A shot waiting for its next try is left out of the looks until the wait is over.
#[test]
fn a_retried_shot_waits_for_its_backoff() {
    let mut s = StudioSession::new("Shoot", "/in");
    let shot = l(&[("/in/a.cr3", 5)]);
    let t0 = clock(5_000);
    let path = vec!["/in/a.cr3".to_string()];
    for _ in 0..2 {
        s.fresh_at(&shot, t0);
        assert_eq!(s.fresh_at(&shot, t0), path);
        s.retry_at(&path, t0);
    }
    // the second failure waits 4 s
    assert!(s.fresh_at(&shot, t0 + std::time::Duration::from_secs(3)).is_empty());
    assert!(s.fresh_at(&shot, t0 + std::time::Duration::from_secs(3)).is_empty(), "two looks inside the wait: not offered");
    assert!(s.fresh_at(&shot, t0 + std::time::Duration::from_secs(4)).is_empty(), "due: first sight again");
    assert_eq!(s.fresh_at(&shot, t0 + std::time::Duration::from_secs(5)), path, "and settled");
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
