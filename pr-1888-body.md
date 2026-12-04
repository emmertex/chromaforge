Fixes #1886

## Problem

Face recognition gained trained identity prototypes on this branch: training averaged a person's confirmed faces into one centroid, and recognition compared a suggestion against that centroid instead of their faces. Review found three behaviour problems.

1. **A trained person stopped learning.** `suggestion_gallery` skipped every face of a person who had a prototype, so a face confirmed *after* training was never compared against anyone — the prototype froze the identity at the moment it was trained. A person's page had the same rule.
2. **`mode: rebuildNamed` trained people who had no prototype.** That pass is meant to refresh prototypes whose embeddings changed under them; it built one for anyone named in scope, so a plain maintenance run silently changed how people are recognised.
3. **Trained and untrained people were scored on different scales.** A trained person was judged against one centroid, everyone else against the mean of their two best faces. The suggestion threshold and the ranking margin then meant two different things depending on whether somebody had been trained — which is also why training one person shifted the order of the others.

## Change

- `crates/engine/src/face_gallery.rs` (new) is now the one definition of *which faces recognition matches on*: a person's confirmed faces, narrowed to the ones their training chose, widened by the faces confirmed since, minus the ones it left out. A prototype whose training faces have since been renamed, moved to someone else or removed is reported `stale`, and that person's faces are then used as the library holds them. Everyone is scored the same way (`rank_top`'s mean of the best *n* of their own faces); the stored centroid stays as the summary shown in the UI and as the fallback when a person's embeddings are gone.
- `face_prototypes.rs` persists the faces each training left out (`excluded`, `serde(default)`, finite boxes checked, capped), and `is_current()` decides staleness from the faces the library holds now.
- `face_recognize.rs`: `similar()` and `suggestion_gallery()` both read `face_gallery`; `apply_prototype_training` records `excluded` per person and reports `excluded`/`stale`; `faces.trainPrototypes` takes `merge` (add these faces instead of choosing again) and reports `excludedFaces`; `faces.prototypes` and `faces.person` report `excluded` and `stale`; `mode: rebuildNamed` narrows its targets to the people who already have a prototype and re-embeds only their faces; a photo that will not open no longer fails the whole training (it counts as a missing embedding).
- UI: a person's page badges a prototype **Stale** (with what to do about it) and says how many of their confirmed faces are left out of matching; **Train Prototype** on one face adds it (`merge: true`) instead of retraining from that face alone; Face Maintenance's **Rebuild Named Faces** says it refreshes only the people already trained.
- Translations for all 17 fork catalogs (4 new messages, plain and format), the manual pages, `docs/faces.md`, the parity tracker, and the What's New and changelog entries.

**Not in this PR:** no new UI for picking single faces in or out of a person's prototype beyond the existing selections and per-person cap (the recorded set is exactly what training chose), and no change to how unknowns are grouped beyond using the same gallery.

## How it was checked

- [x] `cargo xtask ci --fast` (fmt, brand, quarantine, docs, notes, i18n, windows, clippy `--workspace --all-targets -D warnings`, heif, stamp, parity, tests) passed on the previous commit of this branch (run 47294253181, 4m35s); the new commit re-runs it
- [x] Tests that fail without the change: `a_face_named_after_training_is_matched_against_at_once`, `a_face_given_to_someone_else_leaves_the_gallery_and_makes_the_prototype_stale`, `a_trained_person_and_an_untrained_one_are_scored_the_same_way`, `rebuilding_named_faces_refreshes_the_trained_people_and_trains_no_one_new`, `merging_adds_a_face_to_what_a_person_was_trained_on`
- [ ] User-visible change: ran the app and looked at the result — not possible in the agent sandbox (no display and no face model); the person panel's parsing and badges are covered by `panels::person`'s tests and CI's UI tests

## Screenshots

Not applicable: what is new on screen is a **Stale** badge and a longer tooltip on a person's page.

## Merging

- **Overlap:** none found — searching the open pull requests for `1886`, `prototype` and `LR-LIB-PEOPLE` returns only this one.
- **Existing edits and libraries:** no photo, edit, setting or sort order changes. Two things a library that already trained prototypes will notice: a face confirmed after training now counts at once (the fix), and its `face-prototypes-<model id>.json` gains an `excluded` list (older files load with none). Recognition decisions are not photo edits, so no process version applies.
- **Shared numbers taken:** none. The prototype cache keeps `VERSION = 1`, the new fields are `#[serde(default)]`; the catalog `VERSION`, `RENDER_CACHE_VERSION`, `LOOK_VERSION` and the process version are untouched.
- **Where it came from:** not applicable (no decoder, camera or lens data, no fitted constants).
- **New dependencies, `unsafe`, build scripts, network access, spawned processes, deleted files, CI or `xtask` gate changes:** none. One new module, `crates/engine/src/face_gallery.rs`.

## Checklist

- [x] No new panic path in non-test code: no `unwrap` / `expect` / `panic!`, no indexing or unchecked arithmetic on a number from a file, a person or an agent (`get`, `checked_mul`, NaN and char boundaries handled)
- [x] New text on screen goes through `tr()` and has its key in `crates/ui-egui/locales/*.json` (all 17 fork catalogs, plain and format)
- [x] The feature's rows in `docs/parity-checklist.md` are updated in the same commit; `docs/gaps.md` has no prototype entry (the feature is implemented, still partial for the rows' other reasons)
- [x] User-visible change: the manual is updated in the same commit (`docs/manual-site/src/content/docs/library/people.mdx`, `.../ai/faces.mdx`, and `docs/faces.md`); no screenshots it made stale
- [x] New code has a caller: `face_gallery` is used by `similar()` and `suggestion_gallery()`, `merge` by the single-face context menu
- [x] Every new image, icon or other asset has its entry in `assets/ATTRIBUTION.md`; no font or media files added
- [x] Ready to merge
