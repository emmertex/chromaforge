//! Before / After: what the "before" side shows. By default a photo's import state: the photo as
//! it came into the library, with the import's presets and adjustments ([`Photo::before_base`]).
//! It can be set from the current settings, a history step or a version, and copied or swapped
//! with the current settings; what is set is kept with the photo in the library
//! ([`Photo::before`], `Op::SetBefore`, an undo step). The before side always uses the current
//! crop and orientation so the two line up.

use std::sync::Arc;

use lcc_catalog::Photo;
use lcc_develop::DevelopSettings;
use serde_json::{Value, json};

use super::{CommandSpec, bad, cmd, has_active, index_opt, index_req};
use crate::{Result, Session};

impl Session {
    /// The settings the "before" side of photo `p` renders with.
    pub fn before_settings(&self, p: &Photo) -> DevelopSettings {
        let base = p.before_base();
        DevelopSettings { crop: p.develop.crop, orientation: p.develop.orientation, ..base }
    }
}

fn active(s: &Session, c: &str) -> Result<lcc_catalog::PhotoId> {
    s.active().ok_or_else(|| bad(c, "no active photo"))
}

fn state(s: &Session) -> Result<Value> {
    let custom = s.active().and_then(|id| s.catalog.photo(id)).is_some_and(|p| p.before.is_some());
    Ok(json!({"before": if custom { "custom" } else { "import" }}))
}

/// `{source: import | current | history | version, index?, name?}`
fn set_before(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "beforeAfter.setBefore";
    let id = active(s, C)?;
    let photo = s.catalog.photo(id).ok_or_else(|| bad(C, "no photo"))?;
    let source = match p.get("source") {
        None | Some(Value::Null) => "current",
        Some(Value::String(t)) => t.as_str(),
        Some(v) => return Err(bad(C, format!("`source` must be a string (import, current, history, version), got {v}"))),
    };
    let settings: Option<Arc<DevelopSettings>> = match source {
        "import" | "original" => None,
        "current" => Some(photo.develop.clone()),
        "history" => {
            let i = index_req(p, "index", C)?;
            Some(photo.history.get(i).ok_or_else(|| bad(C, format!("no history step {i}")))?.settings.clone())
        }
        // by `index` like every version command; a `name` only when it names one version (names are not unique)
        "version" => {
            let v = match index_opt(p, "index", C)? {
                Some(i) => photo.versions.get(i).ok_or_else(|| bad(C, format!("no version {i}")))?,
                None => {
                    let name = p.get("name").and_then(Value::as_str).ok_or_else(|| bad(C, "version needs `index` (or `name`)"))?;
                    let mut named = photo.versions.iter().filter(|v| v.name == name);
                    match (named.next(), named.next()) {
                        (Some(v), None) => v,
                        (None, _) => return Err(bad(C, format!("no version `{name}`"))),
                        (Some(_), Some(_)) => return Err(bad(C, format!("more than one version is called `{name}`: give its `index`"))),
                    }
                }
            };
            Some(v.settings.clone())
        }
        other => return Err(bad(C, format!("unknown source `{other}` (import, current, history, version)"))),
    };
    // kept with the photo in the library, one undo step
    if photo.before != settings {
        s.commit("Set Before", lcc_catalog::Op::SetBefore { id, before: settings })?;
    }
    state(s)
}

/// Copy the before settings to the photo (an edit, undoable); `swap` also makes the old
/// current settings the new before. Either is one undo step.
fn before_to_after(s: &mut Session, swap: bool) -> Result<Value> {
    before_to_after_with(s, swap, Session::commit)
}

/// What commits the second half of a swap (the new before side): [`Session::commit`], or in a test a commit that fails,
/// which no real edit of an existing photo does.
type CommitSecond = fn(&mut Session, &str, lcc_catalog::Op) -> Result<()>;

fn before_to_after_with(s: &mut Session, swap: bool, commit_second: CommitSecond) -> Result<Value> {
    let c = if swap { "beforeAfter.swap" } else { "beforeAfter.copyBeforeToAfter" };
    let id = active(s, c)?;
    let photo = s.catalog.photo(id).ok_or_else(|| bad(c, "no photo"))?;
    let after = photo.develop.clone();
    let before = photo.before_base();
    let label = if swap { "Swap Before and After" } else { "Copy Before to After" };
    let mark = s.undo_mark();
    s.set_develop(id, before, label)?;
    if swap {
        if let Err(e) = commit_second(s, label, lcc_catalog::Op::SetBefore { id, before: Some(after) }) {
            // half a swap is not left behind
            let done = super::steps_since(s, mark);
            return Err(match super::take_back_steps(s, done) {
                Ok(()) => e,
                Err(u) => bad(c, format!("{e} (and the first half could not be taken back: {u})")),
            });
        }
        let steps = super::steps_since(s, mark);
        s.merge_undo(steps, label);
    }
    state(s)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "beforeAfter.setBefore",
            "Set Before",
            [],
            None,
            "{source: import|current|history|version, index? (history step or version), name? (a version, when only one has it)}: what the before side shows (kept with the photo in the library; an undo step)",
            has_active,
            set_before
        ),
        cmd!(
            "beforeAfter.copyAfterToBefore",
            "Copy After's Settings to Before",
            ["View", "Before/After"],
            Some("Cmd+Alt+Shift+Left"),
            "{}",
            has_active,
            |s, _| { set_before(s, &json!({"source": "current"})) }
        ),
        cmd!(
            "beforeAfter.copyBeforeToAfter",
            "Copy Before's Settings to After",
            ["View", "Before/After"],
            Some("Cmd+Alt+Shift+Right"),
            "{}",
            has_active,
            |s, _| { before_to_after(s, false) }
        ),
        cmd!("beforeAfter.swap", "Swap Before and After Settings", ["View", "Before/After"], Some("Cmd+Alt+Shift+Up"), "{}", has_active, |s, _| {
            before_to_after(s, true)
        }),
        cmd!("beforeAfter.resetBefore", "Reset Before to Import State", ["View", "Before/After"], None, "{}", has_active, |s, _| {
            set_before(s, &json!({"source": "import"}))
        }),
    ]
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::{EngineError, Session};

    fn demo() -> (Session, lcc_catalog::PhotoId) {
        let s = Session::with_demo();
        let id = s.active().unwrap();
        (s, id)
    }

    fn photo(s: &Session) -> &lcc_catalog::Photo {
        s.catalog.photo(s.active().unwrap()).unwrap()
    }

    /// The before side follows the photo's crop and orientation (a rotated photo's Before pane is not unrotated).
    #[test]
    fn the_before_side_uses_the_current_crop_and_orientation() {
        let (mut s, id) = demo();
        let import = s.catalog.photo(id).unwrap().import_defaults();
        s.execute("crop.set", &json!({"rect": [0.1, 0.1, 0.9, 0.9]})).unwrap();
        s.execute("photo.rotateRight", &json!({})).unwrap();
        let now = photo(&s).develop.clone();
        assert_ne!(now.orientation, import.orientation, "the photo is rotated");
        assert_ne!(now.crop, import.crop, "and cropped");
        let b = s.before_settings(photo(&s));
        assert_eq!((b.crop, b.orientation), (now.crop, now.orientation));
    }

    /// Copy Before to After and Swap are one edit each, and one Undo takes all of it back, the photo's crop and
    /// orientation included. (Whether the photo's own crop and orientation survive the copy is an open question the
    /// module doc and the command disagree on; nothing here pins either answer.)
    #[test]
    fn copy_before_to_after_and_swap_are_one_undoable_edit() {
        for swap in [false, true] {
            let (mut s, id) = demo();
            let import = s.catalog.photo(id).unwrap().import_defaults();
            s.execute("develop.set", &json!({"values": {"light.exposure": 1.5}})).unwrap();
            s.execute("crop.set", &json!({"rect": [0.1, 0.1, 0.9, 0.9]})).unwrap();
            s.execute("photo.rotateRight", &json!({})).unwrap();
            let mine = photo(&s).develop.clone();
            let mark = s.undo_mark();
            s.execute(if swap { "beforeAfter.swap" } else { "beforeAfter.copyBeforeToAfter" }, &json!({})).unwrap();
            assert_eq!(s.undo_mark() - mark, 1, "swap: {swap}");
            assert_eq!(photo(&s).develop.light.exposure, import.light.exposure, "the tone settings are the before side's, swap: {swap}");
            if swap {
                assert_eq!(photo(&s).before.as_deref().map(|b| b.light.exposure), Some(1.5), "the old settings are the before side");
            }
            s.undo_step().unwrap();
            assert_eq!(photo(&s).develop, mine, "one Undo puts everything back, swap: {swap}");
            if swap {
                assert!(photo(&s).before.is_none(), "and the before side is as it was");
            }
        }
    }

    /// A swap whose second half cannot be committed leaves nothing of the first: the photo, its before side, the
    /// undo history and the redo stack are as they were, and the error is the commit's own.
    #[test]
    fn a_swap_whose_second_half_fails_is_taken_back_whole() {
        let (mut s, _) = demo();
        s.execute("develop.set", &json!({"values": {"light.exposure": 1.5}})).unwrap();
        let (develop, before, mark, undo) = (photo(&s).develop.clone(), photo(&s).before.clone(), s.undo_mark(), s.undo.len());
        let e = super::before_to_after_with(&mut s, true, |_, _, _| Err(EngineError::Other("second commit refused".into()))).unwrap_err().to_string();
        assert!(e.contains("second commit refused") && !e.contains("could not be taken back"), "{e}");
        assert_eq!(photo(&s).develop, develop, "the first half is undone");
        assert_eq!(photo(&s).before, before);
        assert_eq!((s.undo_mark(), s.undo.len()), (mark, undo), "no step of the swap is left");
        assert!(s.redo.is_empty(), "and nothing to redo");
        // the command still works afterwards
        s.execute("beforeAfter.swap", &json!({})).unwrap();
        assert_ne!(photo(&s).develop.light.exposure, 1.5);
    }

    /// When the first half cannot be taken back either, the error says both, and says the first half is still there.
    #[test]
    fn a_swap_that_cannot_be_taken_back_says_so() {
        let (mut s, _) = demo();
        s.execute("develop.set", &json!({"values": {"light.exposure": 1.5}})).unwrap();
        let e = super::before_to_after_with(&mut s, true, |s, _, _| {
            // the photo goes (by a path the swap does not know), so its first half has nothing to be undone on
            if let Some(id) = s.active() {
                let _ = s.catalog.apply(lcc_catalog::Op::RemovePhoto { id });
            }
            Err(EngineError::Other("second commit refused".into()))
        })
        .unwrap_err()
        .to_string();
        assert!(e.contains("second commit refused") && e.contains("could not be taken back"), "{e}");
    }

    /// Swap is ONE undo step, also when the history is full, and one Redo does it again.
    #[test]
    fn swap_is_one_undo_step_with_a_full_history_too() {
        for full in [false, true] {
            let (mut s, _) = demo();
            s.execute("develop.set", &json!({"values": {"light.exposure": 1.5}})).unwrap();
            if full {
                for i in 0..crate::UNDO_STEPS + 2 {
                    s.execute("photo.rate", &json!({"rating": i % 5 + 1})).unwrap();
                }
                assert_eq!(s.undo.len(), crate::UNDO_STEPS);
            }
            let exposure = |s: &Session| photo(s).develop.light.exposure;
            let before = photo(&s).before.clone();
            let mark = s.undo_mark();
            s.execute("beforeAfter.swap", &json!({})).unwrap();
            assert_eq!(s.undo_mark() - mark, 1, "full: {full}");
            assert_ne!(exposure(&s), 1.5);
            assert_eq!(photo(&s).before.as_deref().map(|b| b.light.exposure), Some(1.5));
            s.undo_step().unwrap();
            assert_eq!(exposure(&s), 1.5, "one Undo: the settings are back");
            assert_eq!(photo(&s).before, before, "and the before side");
            s.redo_step().unwrap();
            assert_eq!(photo(&s).before.as_deref().map(|b| b.light.exposure), Some(1.5), "Redo swaps again");
        }
    }

    /// `setBefore` is an undo step; setting what is there already adds none.
    #[test]
    fn set_before_is_an_undo_step_and_the_same_again_adds_none() {
        let (mut s, _) = demo();
        s.execute("develop.set", &json!({"values": {"light.exposure": 0.5}})).unwrap();
        let mark = s.undo_mark();
        s.execute("beforeAfter.setBefore", &json!({"source": "current"})).unwrap();
        assert_eq!(s.undo_mark() - mark, 1);
        assert!(photo(&s).before.is_some());
        s.undo_step().unwrap();
        assert!(photo(&s).before.is_none(), "Undo puts the import state back");
        // import twice (and the alias): the second changes nothing, so no step
        let mark = s.undo_mark();
        assert_eq!(s.execute("beforeAfter.setBefore", &json!({"source": "import"})).unwrap()["before"], "import");
        s.execute("beforeAfter.setBefore", &json!({"source": "original"})).unwrap();
        assert_eq!(s.undo_mark(), mark);
        // current twice: one step
        s.execute("beforeAfter.setBefore", &json!({})).unwrap();
        s.execute("beforeAfter.setBefore", &json!({})).unwrap();
        assert_eq!(s.undo_mark() - mark, 1);
    }

    /// Sources and indexes: what is refused, and the edges of the history.
    #[test]
    fn set_before_refuses_bad_sources_and_indexes() {
        let (mut s, _) = demo();
        s.execute("develop.set", &json!({"values": {"light.exposure": 0.5}})).unwrap();
        let steps = photo(&s).history.len();
        assert!(steps > 0);
        let run = |s: &mut Session, p: serde_json::Value| s.execute("beforeAfter.setBefore", &p);
        for bad in [
            json!({"source": 5}),
            json!({"source": true}),
            json!({"source": "nowhere"}),
            json!({"source": "history"}),
            json!({"source": "history", "index": steps}),
            json!({"source": "history", "index": 1.5}),
            json!({"source": "history", "index": -1}),
            json!({"source": "history", "index": "0"}),
            json!({"source": "history", "index": 4_294_967_297_u64}),
            json!({"source": "version"}),
            json!({"source": "version", "name": "nothing"}),
            json!({"source": "version", "index": 0}),
            json!({"source": "version", "index": 0.5}),
        ] {
            assert!(run(&mut s, bad.clone()).is_err(), "{bad}");
        }
        assert!(photo(&s).before.is_none(), "nothing was set");
        // the last step is there, one more is not
        run(&mut s, json!({"source": "history", "index": steps - 1})).unwrap();
        run(&mut s, json!({"source": "history", "index": steps as f64 - 1.0})).unwrap();
    }

    /// A version is addressed by index; a name only when it is one version's: names are not unique.
    #[test]
    fn a_version_is_set_by_index_and_a_repeated_name_is_refused() {
        let (mut s, _) = demo();
        s.execute("develop.set", &json!({"values": {"light.exposure": 1.0}})).unwrap();
        s.execute("version.create", &json!({"name": "Snap"})).unwrap();
        s.execute("develop.set", &json!({"values": {"light.exposure": -1.0}})).unwrap();
        s.execute("version.create", &json!({"name": "Snap"})).unwrap();
        s.execute("version.create", &json!({"name": "Other"})).unwrap();
        let exposure = |s: &Session| s.before_settings(photo(s)).light.exposure;
        s.execute("beforeAfter.setBefore", &json!({"source": "version", "index": 1})).unwrap();
        assert_eq!(exposure(&s), -1.0, "the second Snap, not the first");
        s.execute("beforeAfter.setBefore", &json!({"source": "version", "index": 0})).unwrap();
        assert_eq!(exposure(&s), 1.0);
        let e = s.execute("beforeAfter.setBefore", &json!({"source": "version", "name": "Snap"})).unwrap_err().to_string();
        assert!(e.contains("more than one"), "{e}");
        s.execute("beforeAfter.setBefore", &json!({"source": "version", "name": "Other"})).unwrap();
        assert!(s.execute("beforeAfter.setBefore", &json!({"source": "version", "index": 3})).is_err(), "index == len");
    }
}
