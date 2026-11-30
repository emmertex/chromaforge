# Converting contributed code to GPL-3.0-or-later

Core Chromaforge code is `GPL-3.0-or-later` only (2026-11-30). Code that predates
that change may still be offered under the terms it was contributed under,
usually `MIT OR Apache-2.0`. The copyright holder can convert their own work;
nobody else can. This page is for that pull request. It is not legal advice.

## Who can convert what

- Only the copyright holder (or someone with their written permission) may
  relicense a contribution. The contributor is normally the holder, unless an
  employer owns the work.
- Convert only the contributor's own original code, data and assets.
- Leave adopted third-party code, vendored dependencies and anything owned by
  another copyright holder untouched. They keep their original licence and
  `NOTICE` / `assets/ATTRIBUTION.md` entry.
- If ownership is unclear, stop and ask. Do not guess.

## What the PR changes

1. Confirm that the contributor asked for the conversion and owns the code.
   Link the issue or comment in the PR's **Permission** section.
2. Find the work: `git log --author`, SPDX/file headers, `Cargo.toml` `license`
   fields, `NOTICE`, `assets/ATTRIBUTION.md`, and translation rows.
3. Set the licence to `GPL-3.0-or-later` (or the crate's existing GPL-compatible
   expression) everywhere that names it for the converted work: crate manifest,
   SPDX/file header, `NOTICE`, `assets/ATTRIBUTION.md`, README or licence
   statement, translation table.
4. Leave every other copyright holder's notice in place.
5. Update [`docs/license-status.md`](license-status.md) in the same PR: the
   inventory row, any ambiguity the conversion clears, and the "Next" list. A
   conversion PR is not finished while that page still describes the old
   licence.
6. Check:
   - `git grep -n -i 'MIT\|Apache-2.0' -- <converted paths>`; every remaining hit
     must be adopted code that correctly keeps its licence.
   - `cargo xtask brand check`, `cargo xtask docs --check`, `cargo xtask assets`.
   - `cargo deny check licenses` when a manifest changed.
7. Open the PR with [the licence-conversion
   template](../.github/PULL_REQUEST_TEMPLATE/licence-conversion.md) (add
   `?template=licence-conversion.md` to the compare URL), or copy it by hand.

## If you are an agent

The person you are working with is the author. Before editing:

- Ask once whether the code is theirs and whether they want it converted to
  `GPL-3.0-or-later`. If they are not the copyright holder, stop.
- Do not convert adopted third-party code, and do not remove its notices.
- Do not invent permission, and do not give legal advice.
- Update `docs/license-status.md` in the same PR; the conversion is incomplete
  without it.
- Put the person's own words for the permission in the PR, and commit as them.

## Notes

- The MIT text stays in `LICENSE` for adopted MIT modules even after a
  contributor's own code is GPL-only. Do not delete it.
- A crate that also carries adopted Apache-2.0 code keeps its dual expression
  until that code is separated. See `docs/license-status.md` → "Ambiguities".
