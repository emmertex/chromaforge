//! The prose that states the graphics card's recovery rule says what the constants say: "five" and "ten minutes" are
//! words in the `app.gpu` documentation and the parity checklist, and a change to `MAX_RECOVERIES` or `STABLE_FOR` that
//! leaves them behind fails here (REVIEW2-56).

/// A count as the prose writes it (up to twenty: past it, the test is to say how).
fn word(n: u64) -> &'static str {
    const WORDS: [&str; 21] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
        "twenty",
    ];
    usize::try_from(n).ok().and_then(|i| WORDS.get(i)).copied().unwrap_or_else(|| panic!("{n} has no word in the prose test: add it"))
}

#[test]
fn the_gpu_recovery_prose_follows_the_constants() {
    let cap = word(u64::from(lcc_gpu::MAX_RECOVERIES));
    let minutes = lcc_gpu::STABLE_FOR.as_secs();
    assert_eq!(minutes % 60, 0, "STABLE_FOR is a whole number of minutes, as the prose says it");
    let held = format!("worked for {} minutes", word(minutes / 60));
    let doc = crate::cmd::find_command("app.gpu").expect("the app.gpu command").params;
    assert!(doc.contains(&format!("{cap}, with failed attempts counted")), "app.gpu's `recoveries` says {cap}: {doc}");
    assert!(doc.contains(&held), "app.gpu's `recoveries` says it is forgiven after {held}");
    let checklist = include_str!("../../../docs/parity-checklist.md");
    let row = checklist.lines().find(|l| l.starts_with("| LR-BEHAV-GPU ")).expect("the LR-BEHAV-GPU row");
    assert!(row.contains(&format!("at most {cap} times in a run of losses")), "the checklist row says {cap}");
    assert!(row.contains(&held), "the checklist row says {held}");
}
