//! A file a command writes is never one it reads, nor another it writes: a mistyped or repeated name must not replace a
//! photo.

use std::path::Path;

use lcc_engine::catalog::safe_file::same_file;

/// Whether the two names are one file: the same file on disk (another spelling, a link), or, for files not there yet,
/// the same absolute path.
fn same(a: &Path, b: &Path) -> bool {
    same_file(a, b) || matches!((std::path::absolute(a), std::path::absolute(b)), (Ok(x), Ok(y)) if x == y)
}

/// Whether writing both would leave one file: [`same`], or, while either is not there to ask the disk about, names that
/// differ only as a volume ignoring letter case and Unicode form ignores ([`lcc_engine::path_key`], as export decides).
fn same_output(a: &Path, b: &Path) -> bool {
    let key = |p: &Path| std::path::absolute(p).ok().and_then(|p| p.to_str().map(lcc_engine::path_key));
    same(a, b) || (!(a.exists() && b.exists()) && key(a).zip(key(b)).is_some_and(|(x, y)| x == y))
}

/// Refuses an output (the option that names it, and the file) that is one of `inputs` or an earlier output, however it
/// is spelled. Call before anything is written.
pub(crate) fn check(outputs: &[(&str, &Path)], inputs: &[&Path]) -> Result<(), String> {
    for (i, (flag, out)) in outputs.iter().enumerate() {
        if inputs.iter().any(|input| same(out, input)) {
            return Err(format!("{flag} {} would replace a file that is read: choose another name", out.display()));
        }
        if let Some((other, _)) = outputs.iter().take(i).find(|(_, earlier)| same_output(out, earlier)) {
            return Err(format!("{other} and {flag} name the same file, {}: the second would replace the first", out.display()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_output_is_no_input_and_no_other_output_however_it_is_spelled() {
        let d = lcc_testkit::TempDir::new("lcc-cli-outputs");
        let (a, b) = (d.join("a.raw"), d.join("b.json"));
        std::fs::write(&a, "a").unwrap();
        let hard = d.join("hard");
        std::fs::hard_link(&a, &hard).unwrap();
        let dotted = d.join(".").join("a.raw");
        for out in [&a, &hard, &dotted] {
            assert!(check(&[("--save", out)], &[&a]).is_err(), "{out:?}");
        }
        assert_eq!(check(&[("--save", &b)], &[&a]), Ok(()));
        // neither is there yet
        let dotted_b = d.join(".").join("b.json");
        assert!(check(&[("--save", &b), ("--report", &dotted_b)], &[&a]).is_err());
        assert_eq!(check(&[("--save", &b), ("--report", &d.join("c.json"))], &[&a]), Ok(()));
        // names a case-insensitive volume, or one that ignores Unicode form, takes for one
        for (x, y) in [("out.png", "OUT.PNG"), ("stra\u{df}e.png", "STRASSE.png"), ("\u{e9}.png", "e\u{301}.png")] {
            assert!(check(&[("-o", &d.join(x)), ("--diff", &d.join(y))], &[&a]).is_err(), "{x} {y}");
        }
        assert_eq!(check(&[("-o", &d.join("out.png")), ("--diff", &d.join("out2.png"))], &[&a]), Ok(()));
    }
}
