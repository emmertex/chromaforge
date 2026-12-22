//! A process that ends at a point of the turn, as a crash does: the test binary starts itself again as a child, which
//! ends itself with `std::process::abort()` (that works on Windows too), and the parent opens what is left.

use super::*;

const CHILD: &str = "import_turn::tests::kill::child_that_ends_at_a_point";

#[test]
fn a_process_that_ends_at_a_point_of_the_turn_leaves_the_library_before_the_chunk_or_after_it() {
    // (the point, and whether the chunk is in the store when the process ends there)
    let table = [
        ("turn.before-persist", false),
        ("turn.before-apply", false),
        ("turn.applied", false),
        ("turn.before-checkpoint", false),
        ("checkpoint.begin", false),
        ("checkpoint.encoded", false),
        ("checkpoint.half", false),
        ("checkpoint.before-commit", false),
        ("checkpoint.landed", true),
        ("checkpoint.log-reset", true),
        ("turn.after-checkpoint", true),
        ("turn.durable", true),
    ];
    let (before, after) = before_and_after("kill-ref", &first_chunk());
    for (n, (point, in_store)) in table.into_iter().enumerate() {
        let (dir, s) = env(&format!("kill-{n}"));
        let seeded = dump(&s);
        drop(s);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CHILD, "--ignored", "--test-threads=1", "--nocapture"])
            .env("IMPORT_KILL_DIR", dir.path())
            .env("IMPORT_KILL_POINT", point)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(!status.success(), "{point}: the child was to end at the point");
        let s = reopen(&dir);
        let found = dump(&s);
        assert_eq!(seeded, before);
        assert_eq!(&found, if in_store { &after } else { &before }, "{point}");
    }
}

/// The child: opens the library the parent made, arms an abort at the point, and runs the chunk.
#[test]
#[ignore = "the child of a_process_that_ends_at_a_point_of_the_turn_leaves_the_library_before_the_chunk_or_after_it"]
fn child_that_ends_at_a_point() {
    let (Some(dir), Some(point)) = (std::env::var_os("IMPORT_KILL_DIR"), std::env::var("IMPORT_KILL_POINT").ok()) else { return };
    let mut s = Session::new().with_fs();
    s.open_library(&dir, false).unwrap();
    let run = s.begin_import_run().unwrap();
    let point: &'static str = Box::leak(point.into_boxed_str());
    fault::arm_point(point, 0, Action::Abort);
    let out = run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk());
    panic!("the process was to end at `{point}`, and the turn returned {out:?}");
}
