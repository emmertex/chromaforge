//! Issue #99: one process per library.

use std::path::PathBuf;

use crate::lock::{LOCK, MAX_OWNER_BYTES, OWNER};
use crate::*;

/// Serializes in-process lock tests so fork/exec in `lock_held_by_another_process_is_released_when_it_dies` doesn't briefly hold another test's FD.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-lock-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn second_opener_is_refused_until_the_first_lets_go() {
    let _serial = serial();
    let dir = temp_dir("twice");
    let first = LibraryLock::acquire(&dir, lcc_brand::DISPLAY_NAME).unwrap();
    assert!(first.held());
    let owner: LockOwner = serde_json::from_slice(&std::fs::read(dir.join(OWNER)).unwrap()).unwrap();
    assert_eq!((owner.pid, owner.program.as_str()), (std::process::id(), lcc_brand::DISPLAY_NAME));

    let e = LibraryLock::acquire(&dir, "lcc-cli").unwrap_err();
    let LockError::InUse(Some(who)) = &e else { panic!("{e:?}") };
    assert_eq!(who.pid, std::process::id());
    let msg = e.to_string();
    assert!(
        msg.contains(&format!("already open in {}", lcc_brand::DISPLAY_NAME)) && msg.contains(&format!("process {}", std::process::id())),
        "{msg}"
    );

    drop(first);
    assert!(!dir.join(OWNER).exists(), "the owner note goes with the lock");
    assert!(dir.join(LOCK).exists(), "the lock file itself may stay: only a held lock refuses");
    let again = LibraryLock::acquire(&dir, "lcc-cli").unwrap();
    assert!(again.held());
    drop(again);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn leftover_lock_files_are_not_a_lock() {
    let _serial = serial();
    let dir = temp_dir("stale");
    std::fs::write(dir.join(LOCK), b"").unwrap();
    std::fs::write(dir.join(OWNER), br#"{"pid":999999,"host":"elsewhere","program":"Other","version":"0.2.0","since":1}"#).unwrap();
    let l = LibraryLock::acquire(&dir, lcc_brand::DISPLAY_NAME).unwrap();
    assert!(l.held());
    let owner: LockOwner = serde_json::from_slice(&std::fs::read(dir.join(OWNER)).unwrap()).unwrap();
    assert_eq!(owner.pid, std::process::id(), "the note now names this process");
    drop(l);
    let _ = std::fs::remove_dir_all(&dir);
}

/// #1502: replace symlink at `catalog.lock.owner` rather than writing through it.
#[cfg(unix)]
#[test]
fn a_link_at_the_owner_note_is_never_written_through() {
    let _serial = serial();
    let dir = temp_dir("owner-link");
    let victim = dir.join("victim.txt");
    std::fs::write(&victim, b"keep").unwrap();
    std::os::unix::fs::symlink(&victim, dir.join(OWNER)).unwrap();
    let l = LibraryLock::acquire(&dir, lcc_brand::DISPLAY_NAME).unwrap();
    assert!(l.held());
    assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
    assert!(!std::fs::symlink_metadata(dir.join(OWNER)).unwrap().file_type().is_symlink(), "the link was replaced by the note");
    let owner: LockOwner = serde_json::from_slice(&std::fs::read(dir.join(OWNER)).unwrap()).unwrap();
    assert_eq!(owner.pid, std::process::id());
    drop(l);
    assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lock_held_by_another_process_is_released_when_it_dies() {
    let _serial = serial();
    let dir = temp_dir("child");
    let exe = std::env::current_exe().unwrap();
    let mut child = std::process::Command::new(exe)
        .args(["--exact", "tests_lock::lock_holder_child", "--ignored", "--test-threads=1"])
        .env("LC_LOCK_CHILD_DIR", &dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !dir.join("child-locked").exists() {
        assert!(child.try_wait().unwrap().is_none(), "child exited before locking");
        assert!(std::time::Instant::now() < deadline, "child never locked");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let e = LibraryLock::acquire(&dir, lcc_brand::DISPLAY_NAME).unwrap_err();
    let LockError::InUse(Some(who)) = &e else { panic!("{e:?}") };
    assert_eq!(who.pid, child.id());
    assert!(e.to_string().contains("on this computer") || who.host.is_empty(), "{e}");

    child.kill().unwrap(); // SIGKILL: no clean-up runs, like a crash
    child.wait().unwrap();
    assert!(dir.join(OWNER).exists(), "the crashed holder's note is left behind");
    let l = LibraryLock::acquire(&dir, lcc_brand::DISPLAY_NAME).expect("the OS released the dead process's lock");
    assert!(l.held());
    drop(l);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Child helper for `lock_held_by_another_process_is_released_when_it_dies`.
#[test]
#[ignore = "helper process for lock_held_by_another_process_is_released_when_it_dies"]
fn lock_holder_child() {
    let Some(dir) = std::env::var_os("LC_LOCK_CHILD_DIR") else { return };
    let _l = LibraryLock::acquire(std::path::Path::new(&dir), "lcc-cli").unwrap();
    std::fs::write(std::path::Path::new(&dir).join("child-locked"), b"").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(120));
}

/// #680: `Drop` must explicitly unlock `flock` so forked-but-not-yet-execed child FD copies don't hold the lock.
#[cfg(unix)]
#[test]
fn the_library_is_free_once_dropped_even_if_a_child_holds_a_copy() {
    let dir = temp_dir("copy");
    let first = LibraryLock::acquire(&dir, lcc_brand::DISPLAY_NAME).unwrap();
    let copy = first.descriptor_copy().unwrap();
    drop(first);
    let again = LibraryLock::acquire(&dir, "lcc-cli").expect("the library is free once its LibraryLock is dropped");
    assert!(again.held());
    drop((again, copy));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same for the shared hold taken to read a library without opening it (`load_readonly`, an import from it).
#[cfg(unix)]
#[test]
fn the_library_is_free_once_a_read_hold_is_dropped_even_if_a_child_holds_a_copy() {
    let dir = temp_dir("read-copy");
    drop(LibraryLock::acquire(&dir, lcc_brand::DISPLAY_NAME).unwrap());
    let hold = crate::lock::hold_for_reading(&dir).unwrap().expect("a library with a lock file is held");
    assert!(LibraryLock::acquire(&dir, "lcc-cli").is_err(), "no program opens it while it is read");
    let copy = hold.descriptor_copy().unwrap();
    drop(hold);
    let after = LibraryLock::acquire(&dir, "lcc-cli").expect("the library is free once the hold is dropped");
    assert!(after.held());
    drop((after, copy));
    let _ = std::fs::remove_dir_all(&dir);
}

/// #680 stress test: concurrent process spawning vs rapid lock/unlock cycles.
#[cfg(unix)]
#[test]
fn dropping_the_lock_frees_the_library_while_another_thread_spawns_processes() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    /// Children spawned while the lock cycles, at least, before the test may stop.
    const CHILDREN: usize = 5;

    let dir = temp_dir("spawn");
    let stop = Arc::new(AtomicBool::new(false));
    let count = Arc::new(AtomicUsize::new(0));
    let spawner = {
        let (stop, count) = (Arc::clone(&stop), Arc::clone(&count));
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if let Ok(mut c) = std::process::Command::new("true").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn()
                {
                    let _ = c.wait();
                    count.fetch_add(1, Ordering::Relaxed);
                }
            }
            count.load(Ordering::Relaxed)
        })
    };
    let t0 = Instant::now();
    let enough = |cycles: usize| (cycles >= 200_000 || t0.elapsed() >= Duration::from_millis(300)) && count.load(Ordering::Relaxed) >= CHILDREN;
    let mut cycles = 0usize;
    let mut refused = Vec::new();
    while !enough(cycles) && t0.elapsed() < Duration::from_secs(60) {
        match LibraryLock::acquire(&dir, lcc_brand::DISPLAY_NAME) {
            Ok(l) => assert!(l.held()), // dropped here: the next cycle must get it back
            Err(e) => refused.push(format!("cycle {cycles}: {e:?}")),
        }
        cycles += 1;
    }
    stop.store(true, Ordering::Relaxed);
    let spawned = spawner.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(spawned > 0, "the spawning thread never got a child off the ground");
    assert!(
        refused.is_empty(),
        "{} of {cycles} re-acquires refused while {spawned} children were spawned: {:?}",
        refused.len(),
        &refused[..refused.len().min(3)]
    );
}

/// #2552: never lock through or create target via symlinked `catalog.lock`.
#[cfg(unix)]
#[test]
fn a_link_at_the_lock_file_is_never_created_or_locked_through() {
    use std::os::unix::fs::symlink;
    let _serial = serial();
    let dir = temp_dir("lock-link");
    let victim = dir.join("victim.txt");
    std::fs::write(&victim, b"keep").unwrap();
    symlink(&victim, dir.join(LOCK)).unwrap();
    let l = LibraryLock::acquire(&dir, "the app").unwrap();
    assert!(!l.held(), "locked through the link");
    assert!(std::fs::File::open(&victim).unwrap().try_lock().is_ok(), "the link's target is locked");
    drop(l);
    assert_eq!(std::fs::read(&victim).unwrap(), b"keep");

    let dangling = temp_dir("lock-dangling");
    let target = dangling.join("made-through-link");
    symlink(&target, dangling.join(LOCK)).unwrap();
    assert!(!LibraryLock::acquire(&dangling, "the app").unwrap().held());
    assert!(!target.exists(), "a dangling link's target was created");
    for d in [&dir, &dangling] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// #3240: Unix-only (Windows blocks renaming open lock dir); don't remove another holder's owner note if dir was swapped.
#[cfg(unix)]
#[test]
fn dropping_the_lock_keeps_an_owner_note_that_names_someone_else() {
    let _serial = serial();
    let dir = temp_dir("swapped");
    let moved = dir.with_extension("moved");
    let _ = std::fs::remove_dir_all(&moved);
    let l = LibraryLock::acquire(&dir, lcc_brand::DISPLAY_NAME).unwrap();
    assert!(l.held());
    std::fs::rename(&dir, &moved).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let other = br#"{"pid":999999,"host":"elsewhere","program":"other","version":"0.2.0","since":1}"#;
    std::fs::write(dir.join(OWNER), other).unwrap();
    drop(l);
    assert_eq!(std::fs::read(dir.join(OWNER)).unwrap(), other, "another holder's note stays");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&moved);
}

/// A valid owner note of exactly `len` bytes (padded with the whitespace JSON ignores).
fn owner_note_of_len(len: u64) -> Vec<u8> {
    let mut note = br#"{"pid":7,"program":"held"}"#.to_vec();
    note.resize(usize::try_from(len).unwrap(), b' ');
    note
}

/// What the second opener is told when the holder's owner note can't be used: still a refusal (the OS lock is what
/// refuses), just without a name: `InUse(None)`, "another program". The note is a best-effort hint: missing, empty,
/// garbage, the wrong shape, a link, or over the cap (below / at / above `MAX_OWNER_BYTES`) never makes the lock fail.
#[test]
fn a_holder_whose_owner_note_cannot_be_used_is_still_refused_just_without_a_name() {
    let _serial = serial();
    let dir = temp_dir("owner-unusable");
    let first = LibraryLock::acquire(&dir, lcc_brand::DISPLAY_NAME).unwrap();
    assert!(first.held());
    let note = dir.join(OWNER);
    let refused_with = |bytes: Option<&[u8]>| {
        match bytes {
            Some(b) => std::fs::write(&note, b).unwrap(),
            None => std::fs::remove_file(&note).unwrap(),
        }
        let LockError::InUse(who) = LibraryLock::acquire(&dir, "lcc-cli").unwrap_err();
        who
    };
    for (what, bytes) in [
        ("missing", None),
        ("empty", Some(&b""[..])),
        ("garbage", Some(&b"\xff\xfe not json"[..])),
        ("a list", Some(&b"[1,2]"[..])),
        ("a pid that is a word (another version's shape)", Some(&br#"{"pid":"seven"}"#[..])),
        ("not closed", Some(&br#"{"pid":7,"program":"held""#[..])),
    ] {
        let who = refused_with(bytes);
        assert_eq!(who, None, "{what}");
    }
    let e = LibraryLock::acquire(&dir, "lcc-cli").unwrap_err();
    assert!(e.to_string().contains("already open in another program"), "{e}");

    // the cap: a note of exactly the cap is read, one byte more is not
    let at = owner_note_of_len(MAX_OWNER_BYTES);
    assert_eq!(refused_with(Some(&at)).map(|o| o.pid), Some(7), "at the cap");
    assert_eq!(refused_with(Some(&owner_note_of_len(MAX_OWNER_BYTES - 1))).map(|o| o.pid), Some(7), "just below the cap");
    assert_eq!(refused_with(Some(&owner_note_of_len(MAX_OWNER_BYTES + 1))), None, "just above the cap");

    // unknown fields (a newer version's note) are ignored; a note with no fields is a nameless owner, as written
    let newer = br#"{"pid":7,"program":"held","future":{"a":[1,2]}}"#;
    assert_eq!(refused_with(Some(&newer[..])).map(|o| o.pid), Some(7));
    assert_eq!(refused_with(Some(&b"{}"[..])), Some(LockOwner::default()), "`{{}}` parses as an owner with nothing filled in");

    #[cfg(unix)]
    {
        let victim = dir.join("victim.json");
        std::fs::write(&victim, newer).unwrap();
        std::fs::remove_file(&note).unwrap();
        std::os::unix::fs::symlink(&victim, &note).unwrap();
        let LockError::InUse(who) = LibraryLock::acquire(&dir, "lcc-cli").unwrap_err();
        assert_eq!(who, None, "a link at the note is not followed");
    }
    drop(first);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Dropping the lock reads the owner note under the same cap as acquiring (a huge file planted there is not read
/// whole): a note that names this process but is padded past the cap is not read as this process's own, so it is left
/// where it is (the same note within the cap is removed, `second_opener_is_refused_until_the_first_lets_go`).
#[test]
fn dropping_the_lock_leaves_an_owner_note_that_is_over_the_cap() {
    let _serial = serial();
    let dir = temp_dir("owner-over-cap");
    let l = LibraryLock::acquire(&dir, lcc_brand::DISPLAY_NAME).unwrap();
    let mut note = std::fs::read(dir.join(OWNER)).unwrap();
    let ours = note.clone();
    note.resize(usize::try_from(MAX_OWNER_BYTES).unwrap() + 1, b' ');
    std::fs::write(dir.join(OWNER), &note).unwrap();
    drop(l);
    assert_eq!(std::fs::read(dir.join(OWNER)).unwrap(), note, "left alone");
    // the boundary: the same note padded to exactly the cap is still read as ours, and goes with the lock
    let l = LibraryLock::acquire(&dir, lcc_brand::DISPLAY_NAME).unwrap();
    let mut note = std::fs::read(dir.join(OWNER)).unwrap();
    assert!(note.len() < ours.len() + 64, "a fresh note");
    note.resize(usize::try_from(MAX_OWNER_BYTES).unwrap(), b' ');
    std::fs::write(dir.join(OWNER), &note).unwrap();
    drop(l);
    assert!(!dir.join(OWNER).exists(), "a note of exactly the cap is read, is ours, and is removed");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A `catalog.lock` that can't be opened as a lock (here: a folder there; on a share without `flock` the open itself
/// fails) opens the library unlocked with a warning: pinned as it is, including that a SECOND opener is then not
/// excluded either (nothing protects a second writer there) and no owner note is written for a lock not held.
#[test]
fn a_lock_file_that_cannot_be_opened_leaves_the_library_unprotected_for_everyone() {
    let _serial = serial();
    let dir = temp_dir("lock-unopenable");
    std::fs::create_dir(dir.join(LOCK)).unwrap();
    let first = LibraryLock::acquire(&dir, lcc_brand::DISPLAY_NAME).unwrap();
    let second = LibraryLock::acquire(&dir, "lcc-cli").expect("no lock, so nothing to refuse the second opener with");
    assert!(!first.held() && !second.held());
    assert!(!dir.join(OWNER).exists(), "no note for a lock that is not held");
    drop((first, second));
    assert!(dir.join(LOCK).is_dir(), "left as it was");
    let _ = std::fs::remove_dir_all(&dir);
}
