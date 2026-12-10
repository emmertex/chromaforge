//! Quick Develop (Library): settings applied to every selected photo at once, each from its own
//! state, as one undo step. Relative steps are `develop.quickAdjust`; this adds the absolute
//! choices of the panel (treatment, white balance, crop ratio, auto tone) by running the
//! single-photo command on each target in turn.

use lcc_catalog::PhotoId;
use lcc_develop::WbMode;
use serde_json::{Value, json};

use super::{CommandSpec, bad, cmd, has_selection};
use crate::{Result, Selection, Session};

/// Most photos one call acts on: a scripted call with a huge id list must not run for minutes.
const MAX_PHOTOS: usize = 100_000;
/// Errors listed in a result; the rest are only counted (`failed`, `truncated`).
const MAX_ERRORS: usize = 5;

/// What a call did, per photo: counted, with the first few errors listed.
#[derive(Default)]
struct Outcome {
    changed: usize,
    failed: usize,
    errors: Vec<String>,
}

impl Outcome {
    fn fail(&mut self, id: PhotoId, why: impl std::fmt::Display) {
        self.failed += 1;
        if self.errors.len() < MAX_ERRORS {
            self.errors.push(format!("{}: {why}", id.0));
        }
    }

    /// `changed + failed` is the number of photos asked for; `truncated`: `errors` lists only
    /// the first of the `failed` ones.
    fn into_json(self) -> Value {
        json!({"changed": self.changed, "failed": self.failed, "errors": self.errors, "truncated": self.failed > self.errors.len()})
    }
}

/// Run `command` with `params` on each of `ids` alone (selected and active, so Auto Sync does not
/// spread it to the rest of the selection), then fold the undo steps into one labelled `label`.
/// The selection is put back afterwards (without photos the run deleted); a photo that the command
/// refuses is skipped and reported in `out`, which already holds the photos that were not there to begin with.
fn for_each(s: &mut Session, ids: &[PhotoId], command: &str, params: &Value, label: &str, mut out: Outcome) -> Result<Value> {
    let saved = s.selection.clone();
    let (saved_mask, saved_spot) = (s.active_mask, s.active_spot);
    let mark = s.undo_mark();
    // the history is not cut while the run's steps are still to be folded (it is full in a long session)
    let hold = s.hold_undo();
    for id in ids {
        s.selection = Selection::single(*id);
        match s.run_step(|s| s.execute(command, params)) {
            Ok(_) => out.changed += 1,
            Err(e) => out.fail(*id, e),
        }
    }
    // as it was, minus the photos the run took out of the library (the session's own rule for that)
    s.selection = saved;
    s.active_mask = saved_mask;
    s.active_spot = saved_spot;
    s.drop_gone_from_selection();
    let steps = super::steps_since(s, mark);
    s.merge_undo(steps, label);
    drop(hold);
    s.trim_undo();
    Ok(out.into_json())
}

/// `ids` split into the photos that are in the library and an [`Outcome`] that already lists the others as failed.
fn split_missing(s: &Session, ids: Vec<PhotoId>) -> (Vec<PhotoId>, Outcome) {
    let mut out = Outcome::default();
    let mut there = Vec::with_capacity(ids.len());
    for id in ids {
        if s.catalog.photo(id).is_some() {
            there.push(id);
        } else {
            out.fail(id, "no such photo");
        }
    }
    (there, out)
}

/// The one choice of a call.
enum Choice {
    Treatment(bool),
    Wb(WbMode),
    Aspect(Value),
    AutoTone,
    Preset(String),
}

/// The white balance presets Quick Develop offers: every mode but `custom`, by the name the commands take.
fn wb_presets() -> String {
    let names: Vec<String> = WbMode::ALL
        .iter()
        .filter(|m| **m != WbMode::Custom)
        .filter_map(|m| serde_json::to_value(m).ok())
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    names.join(", ")
}

/// The choice `p` makes: exactly one of `treatment`, `wb`, `aspect`, `autoTone: true`, `preset`
/// (`autoTone: false` and null keys are choices not made); a key of the wrong type, two choices
/// at once or none is an error before anything is done.
fn choice(p: &Value, c: &str) -> Result<Choice> {
    const KEYS: &str = "treatment, wb, aspect, autoTone, preset";
    let given = |k: &str| p.get(k).filter(|v| !v.is_null());
    let text = |k: &str, v: &Value| v.as_str().map(str::to_string).ok_or_else(|| bad(c, format!("`{k}` must be a string")));
    let mut found: Vec<(&str, Choice)> = Vec::new();
    if let Some(v) = given("treatment") {
        let bw = match text("treatment", v)?.as_str() {
            "bw" | "blackAndWhite" => true,
            "color" => false,
            _ => return Err(bad(c, "treatment: color or bw")),
        };
        found.push(("treatment", Choice::Treatment(bw)));
    }
    if let Some(v) = given("wb") {
        // the mode names are `WbMode`'s own (what `develop.wb` reads), not a list typed here
        let m: WbMode =
            serde_json::from_value(Value::String(text("wb", v)?)).map_err(|_| bad(c, format!("`wb` must be one of: {}", wb_presets())))?;
        if m == WbMode::Custom {
            return Err(bad(c, "wb: pick a preset (custom is set with temperature steps)"));
        }
        found.push(("wb", Choice::Wb(m)));
    }
    if let Some(a) = given("aspect") {
        found.push(("aspect", Choice::Aspect(a.clone())));
    }
    if let Some(v) = given("autoTone") {
        match v.as_bool() {
            Some(true) => found.push(("autoTone", Choice::AutoTone)),
            Some(false) => {}
            None => return Err(bad(c, "`autoTone` must be true or false")),
        }
    }
    if let Some(v) = given("preset") {
        found.push(("preset", Choice::Preset(text("preset", v)?)));
    }
    if found.len() > 1 {
        let names: Vec<&str> = found.iter().map(|(k, _)| *k).collect();
        return Err(bad(c, format!("give only one of {KEYS} (got {})", names.join(", "))));
    }
    found.pop().map(|(_, choice)| choice).ok_or_else(|| bad(c, format!("give one of {KEYS}")))
}

/// A preset on `ids`: one batch, one undo step. The photos that are not there are reported;
/// `skipped` names the masks the build could not compute and left out of the preset.
fn apply_preset(s: &mut Session, ids: &[PhotoId], preset: &str, mut out: Outcome) -> Result<Value> {
    let there: Vec<u64> = ids.iter().map(|id| id.0).collect();
    let mut skipped = Value::Array(Vec::new());
    // (nothing to apply it to: no call, so no empty undo step)
    if !there.is_empty() {
        let r = s.execute("preset.apply", &json!({"id": preset, "ids": there}))?;
        skipped = r.get("skipped").cloned().unwrap_or(skipped);
        out.changed = there.len();
    }
    let mut r = out.into_json();
    r["skipped"] = skipped;
    Ok(r)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![cmd!(
        "develop.quickSet",
        "Quick Develop Settings",
        [],
        None,
        "{ids?, treatment?: color|bw, wb?: asShot|auto|daylight|cloudy|shade|tungsten|fluorescent|flash, aspect?: as crop.aspect, autoTone?: true, preset?: preset id}: exactly one choice of the Quick Develop panel applied to every target photo (each from its own settings; Auto Sync does not spread it; a photo named twice once) in one undo step → {changed, failed, errors: [the first few], truncated, skipped? (preset: masks left out)}",
        has_selection,
        |s, p| {
            let c = "develop.quickSet";
            let mut ids = s.targets(p)?;
            if ids.is_empty() {
                return Err(bad(c, "no photo selected"));
            }
            if ids.len() > MAX_PHOTOS {
                return Err(bad(c, format!("too many photos (at most {MAX_PHOTOS})")));
            }
            let choice = choice(p, c)?;
            let mut seen = std::collections::HashSet::new();
            ids.retain(|id| seen.insert(*id));
            // the photos that are not there are told apart once, whichever choice is made
            let (ids, out) = split_missing(s, ids);
            match choice {
                Choice::Treatment(bw) => for_each(s, &ids, "develop.treatment", &json!({"bw": bw}), "Quick Develop: Treatment", out),
                Choice::Wb(mode) => for_each(s, &ids, "develop.wb", &json!({"mode": mode}), "Quick Develop: White Balance", out),
                Choice::Aspect(a) => for_each(s, &ids, "crop.aspect", &json!({"aspect": a}), "Quick Develop: Crop Ratio", out),
                Choice::AutoTone => for_each(s, &ids, "develop.auto", &json!({}), "Quick Develop: Auto Tone", out),
                Choice::Preset(id) => apply_preset(s, &ids, &id, out),
            }
        }
    )]
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::Session;

    fn demo_with(n: usize) -> (Session, Vec<lcc_catalog::PhotoId>) {
        let mut s = Session::with_demo();
        let ids: Vec<lcc_catalog::PhotoId> = s.visible_cloned().iter().take(n).copied().collect();
        let raw: Vec<u64> = ids.iter().map(|i| i.0).collect();
        s.execute("library.select", &json!({"ids": raw})).unwrap();
        (s, ids)
    }

    fn bw(s: &Session, id: lcc_catalog::PhotoId) -> bool {
        s.develop_of(id).unwrap().treatment == lcc_develop::Treatment::Bw
    }

    /// Fill the history to its cap with ratings of the first photo.
    fn fill_history(s: &mut Session) {
        let a = s.active().unwrap();
        for i in 0..crate::UNDO_STEPS + 3 {
            s.execute("photo.rate", &json!({"ids": [a.0], "rating": i % 5 + 1})).unwrap();
        }
        assert_eq!(s.undo.len(), crate::UNDO_STEPS);
    }

    /// With the history at its cap every commit trims one, so the length no longer shows how many
    /// steps a run added: several photos are still one step, and one Undo takes all of it back.
    #[test]
    fn several_photos_are_one_undo_step_when_the_history_is_full() {
        let (mut s, ids) = demo_with(3);
        fill_history(&mut s);
        let mark = s.undo_mark();
        let r = s.execute("develop.quickSet", &json!({"treatment": "bw"})).unwrap();
        assert_eq!(r["changed"], 3, "{r}");
        assert_eq!(s.undo_mark() - mark, 1, "one step, not one per photo");
        assert_eq!(s.undo.len(), crate::UNDO_STEPS, "the history is cut again afterwards");
        assert_eq!(s.undo.last().map(|e| e.label.as_str()), Some("Quick Develop: Treatment"));
        assert!(ids.iter().all(|i| bw(&s, *i)));
        s.undo_step().unwrap();
        assert!(ids.iter().all(|i| !bw(&s, *i)), "one Undo takes it all back");
    }

    /// Each photo is done alone: Auto Sync with several selected must not spread each photo's change to the rest
    /// (the History of each photo grows as it does with Auto Sync off).
    #[test]
    fn auto_sync_does_not_spread_a_quick_develop_choice() {
        let grown = |auto_sync: bool| {
            let (mut s, ids) = demo_with(3);
            s.execute("develop.autoSync", &json!({"on": auto_sync})).unwrap();
            let undo = s.undo.len();
            s.execute("develop.quickSet", &json!({"treatment": "bw"})).unwrap();
            assert_eq!(s.undo.len(), undo + 1, "one undo step");
            assert_eq!(s.selection.ids, ids, "the selection is put back");
            ids.iter().map(|i| s.catalog.photo(*i).unwrap().history.len()).collect::<Vec<_>>()
        };
        let (off, on) = (grown(false), grown(true));
        assert!(off.iter().all(|n| *n > 0), "{off:?}");
        assert_eq!(on, off, "Auto Sync adds no History entries");
    }

    /// An explicit `ids` acts on those photos only, whatever else is selected (Auto Sync on).
    #[test]
    fn explicit_ids_act_on_those_photos_only_with_auto_sync_on() {
        let (mut s, ids) = demo_with(3);
        s.execute("develop.autoSync", &json!({"on": true})).unwrap();
        s.execute("develop.quickSet", &json!({"treatment": "bw", "ids": [ids[0].0]})).unwrap();
        assert!(bw(&s, ids[0]));
        assert!(!bw(&s, ids[1]) && !bw(&s, ids[2]), "the rest of the selection is not edited");
    }

    /// A photo that is not in the library is reported, not run; the others are done.
    #[test]
    fn a_missing_photo_is_reported_and_the_rest_are_done() {
        let (mut s, ids) = demo_with(2);
        let r = s.execute("develop.quickSet", &json!({"treatment": "bw", "ids": [ids[0].0, 987_654_321_u64, ids[1].0]})).unwrap();
        assert_eq!((r["changed"].as_u64(), r["failed"].as_u64()), (Some(2), Some(1)), "{r}");
        assert!(r["errors"][0].as_str().is_some_and(|e| e.starts_with("987654321")), "{r}");
        assert_eq!(r["truncated"], false);
        assert!(bw(&s, ids[0]) && bw(&s, ids[1]));
        assert_eq!(s.selection.ids, ids, "the selection is as it was");
    }

    /// 4 / 5 / 6 failures: the list holds five, the count says how many, `truncated` says the list is cut.
    #[test]
    fn errors_are_listed_up_to_five_and_counted_past_that() {
        let (mut s, ids) = demo_with(1);
        for (failures, listed, truncated) in [(4_usize, 4_usize, false), (5, 5, false), (6, 5, true), (9, 5, true)] {
            let mut list: Vec<u64> = vec![ids[0].0];
            list.extend((0..failures as u64).map(|i| 900_000_000 + i));
            let r = s.execute("develop.quickSet", &json!({"treatment": "color", "ids": list})).unwrap();
            assert_eq!(r["failed"], failures, "{r}");
            assert_eq!(r["errors"].as_array().map(Vec::len), Some(listed), "{r}");
            assert_eq!(r["truncated"], truncated, "{r}");
            assert_eq!(r["changed"], 1, "partial success is reported as such: {r}");
        }
    }

    /// 100000 photos are allowed, 100001 are not (`>`, not `>=`).
    #[test]
    fn the_photo_cap_is_pinned_at_below_and_above() {
        let (mut s, _) = demo_with(1);
        let ids = |n: u64| (0..n).map(|i| 900_000_000 + i).collect::<Vec<_>>();
        let r = s.execute("develop.quickSet", &json!({"treatment": "bw", "ids": ids(99_999)})).unwrap();
        assert_eq!(r["failed"], 99_999, "{r}");
        let r = s.execute("develop.quickSet", &json!({"treatment": "bw", "ids": ids(100_000)})).unwrap();
        assert_eq!(r["failed"], 100_000, "{r}");
        let e = s.execute("develop.quickSet", &json!({"treatment": "bw", "ids": ids(100_001)})).unwrap_err().to_string();
        assert!(e.contains("too many photos"), "{e}");
    }

    /// Ambiguous input is an error, not a silent pick of the first of several.
    #[test]
    fn ambiguous_or_mistyped_choices_are_errors_and_change_nothing() {
        let (mut s, ids) = demo_with(2);
        let undo = s.undo.len();
        for bad in [
            json!({"treatment": "bw", "wb": "auto"}),
            json!({"treatment": "bw", "aspect": "1x1"}),
            json!({"wb": "auto", "autoTone": true}),
            json!({"autoTone": true, "preset": "x"}),
            json!({"treatment": 5}),
            json!({"wb": true}),
            json!({"preset": 3}),
            json!({"autoTone": "yes"}),
            json!({"autoTone": false}),
            json!({"treatment": null}),
            json!({"ids": []}),
            // a value of the right type that is not one of the words
            json!({"treatment": "sepia"}),
            json!({"wb": "custom"}),
            json!({"wb": "Daylight"}),
            json!({"wb": "nonsense"}),
            json!({"wb": ""}),
            // `ids` that are not photo ids are never read as "the selection"
            json!({"treatment": "bw", "ids": "x"}),
            json!({"treatment": "bw", "ids": [1.5]}),
            json!({"treatment": "bw", "ids": [-1]}),
            json!({"treatment": "bw", "ids": [null]}),
            json!({"treatment": "bw", "ids": ["1"]}),
            json!({"treatment": "bw", "ids": 3}),
            json!({"treatment": "bw", "ids": [1, true]}),
        ] {
            assert!(s.execute("develop.quickSet", &bad).is_err(), "{bad}");
        }
        assert_eq!(s.undo.len(), undo, "nothing was done");
        assert!(!bw(&s, ids[0]));
        // `autoTone: false` and null keys are choices not made, so they do not clash; the alias works
        s.execute("develop.quickSet", &json!({"treatment": "blackAndWhite", "autoTone": false, "wb": null})).unwrap();
        assert!(bw(&s, ids[0]) && bw(&s, ids[1]));
    }

    /// Each refusal says what is wrong: `custom` is not a preset, a mode that does not exist lists the ones that do (the
    /// names are `WbMode`'s, so a new mode shows up without this file knowing it), a treatment is `color` or `bw`.
    #[test]
    fn refusals_name_the_problem() {
        let (mut s, _) = demo_with(1);
        let said = |s: &mut Session, p: serde_json::Value| s.execute("develop.quickSet", &p).unwrap_err().to_string();
        assert!(said(&mut s, json!({"wb": "custom"})).contains("custom"));
        let e = said(&mut s, json!({"wb": "nonsense"}));
        assert!(e.contains("asShot") && e.contains("daylight") && !e.contains("custom"), "{e}");
        assert!(said(&mut s, json!({"treatment": "sepia"})).contains("color or bw"));
        let e = said(&mut s, json!({"treatment": "bw", "ids": [1.5]}));
        assert!(e.contains("ids[0]"), "{e}");
        // every preset it lists is accepted
        for mode in ["asShot", "daylight", "cloudy", "shade", "tungsten", "fluorescent", "flash"] {
            let r = s.execute("develop.quickSet", &json!({"wb": mode})).unwrap();
            assert_eq!(r["changed"], 1, "{mode}: {r}");
        }
    }

    /// The selection comes back as the session's own rule makes it (`drop_gone_from_selection`): photos that are not in
    /// the library any more are out of it, and when the active one was among them the mask and spot picked on it go too.
    #[test]
    fn the_selection_is_put_back_by_the_sessions_own_rule() {
        let (mut s, ids) = demo_with(2);
        let ghost = lcc_catalog::PhotoId(987_654_321);
        s.selection = crate::Selection { ids: vec![ghost, ids[0], ids[1]], active: Some(ghost) };
        s.active_mask = Some(3);
        s.active_spot = Some(1);
        s.execute("develop.quickSet", &json!({"treatment": "bw", "ids": [ids[0].0]})).unwrap();
        assert_eq!(s.selection.ids, ids, "the photo that is not there is out of it");
        assert_eq!(s.selection.active, Some(ids[0]), "and the active one is the first left");
        assert_eq!((s.active_mask, s.active_spot), (None, None), "its mask and spot are not the new active photo's");
        // an active photo that is still there keeps its mask and spot, whichever photo the run was on
        s.active_mask = Some(3);
        s.active_spot = Some(1);
        s.execute("develop.quickSet", &json!({"treatment": "color", "ids": [ids[1].0]})).unwrap();
        assert_eq!((s.selection.active, s.active_mask, s.active_spot), (Some(ids[0]), Some(3), Some(1)));
    }

    /// A photo named twice is done once (and counted once).
    #[test]
    fn a_duplicate_id_is_done_once() {
        let (mut s, ids) = demo_with(2);
        let mark = s.undo_mark();
        let r = s.execute("develop.quickSet", &json!({"treatment": "bw", "ids": [ids[0].0, ids[0].0, ids[0].0]})).unwrap();
        assert_eq!(r["changed"], 1, "{r}");
        assert_eq!(s.undo_mark() - mark, 1);
    }

    /// Auto Tone runs on each photo, as one step.
    #[test]
    fn auto_tone_runs_on_each_photo_in_one_step() {
        let (mut s, _) = demo_with(2);
        let mark = s.undo_mark();
        let r = s.execute("develop.quickSet", &json!({"autoTone": true})).unwrap();
        assert_eq!(r["changed"], 2, "{r}");
        assert_eq!(s.undo_mark() - mark, 1);
    }

    /// A preset reports what it did: the photos it ran on, the missing ones as failures, one undo step.
    #[test]
    fn a_preset_reports_real_counts_and_is_one_step() {
        let (mut s, ids) = demo_with(3);
        s.execute("develop.set", &json!({"values": {"light.exposure": 0.5}})).unwrap();
        let pid = s.execute("preset.create", &json!({"name": "Warm", "groups": ["light"]})).unwrap()["id"].as_str().unwrap().to_string();
        let mark = s.undo_mark();
        let r = s.execute("develop.quickSet", &json!({"preset": pid, "ids": [ids[0].0, ids[1].0, 987_654_321_u64]})).unwrap();
        assert_eq!((r["changed"].as_u64(), r["failed"].as_u64()), (Some(2), Some(1)), "{r}");
        assert!(r["skipped"].is_array(), "{r}");
        assert_eq!(s.undo_mark() - mark, 1, "one undo step");
        // nothing there: nothing applied, no step
        let mark = s.undo_mark();
        let r = s.execute("develop.quickSet", &json!({"preset": pid, "ids": [987_654_321_u64]})).unwrap();
        assert_eq!((r["changed"].as_u64(), r["failed"].as_u64()), (Some(0), Some(1)), "{r}");
        assert_eq!(s.undo_mark(), mark);
        assert!(s.execute("develop.quickSet", &json!({"preset": "no-such-preset"})).is_err());
    }
}
