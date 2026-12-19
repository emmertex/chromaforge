<!--
Licence conversion: relicense a contributor's own code from the permissive terms
it was contributed under (usually MIT OR Apache-2.0) to GPL-3.0-or-later.

Agents: read docs/licence-conversion.md first. This is a legally meaningful
change. Convert only code the contributor owns, leave adopted third-party code
and its notices alone, and update docs/license-status.md in this same PR. If
ownership is unclear, stop and ask. Do not give legal advice.

Choose this template from the compare page (add ?template=licence-conversion.md)
or copy it. Delete sections that do not apply, and delete this comment.
-->

## What this converts

<!-- The files, crates or assets, and whose copyright they are. Example:
`crates/foo/` and `crates/ui-egui/locales/xx.json`, copyright @name, previously
MIT OR Apache-2.0. -->

## Permission

<!-- Link the issue or comment where the contributor asks for the conversion, or
say "the author's own PR". -->

- [ ] The copyright holder requested this conversion, or is the author of this PR
- [ ] Every converted file is the contributor's own work, not adopted third-party or vendored code
- [ ] Files owned by other copyright holders are untouched, with their notices intact

## Change

- [ ] Licence fields and headers now say `GPL-3.0-or-later` (or the crate's existing GPL-compatible expression)
- [ ] `NOTICE`, `assets/ATTRIBUTION.md` and any README or licence statement for the converted work updated
- [ ] `docs/license-status.md` updated in this PR: inventory row, ambiguity cleared, and the "Next" list
- [ ] Adopted third-party licences and notices were not weakened or removed

## How it was checked

- [ ] `git grep -n -i 'MIT\|Apache-2.0'` on the converted paths: remaining hits are adopted code and correct
- [ ] `cargo xtask brand check`, `cargo xtask docs --check` and `cargo xtask assets` pass
- [ ] `cargo deny check licenses` passes when a manifest changed (or "no manifest change")

## Notes

<!-- Anything a maintainer should know: files left out on purpose, ownership
questions, or a follow-up. -->
