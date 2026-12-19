# Converting contributed code to GPL-3.0-or-later

Core Chromaforge code is `GPL-3.0-or-later` only (2026-11-30). Older contributions may still be under `MIT OR Apache-2.0`. Only the copyright holder can convert their own work. Not legal advice.

## Scope & eligibility

- Relicense only with copyright holder's consent (or written permission; check employer ownership).
- Convert only the contributor's original code, data, and assets.
- Leave adopted third-party code, vendored deps, and other holders' work untouched (`NOTICE`, `assets/ATTRIBUTION.md`, original licences stay).
- Unclear ownership → stop and ask.

## PR steps

1. Confirm contributor requested conversion and owns the code; link issue/comment in PR **Permission** section.
2. Locate work: `git log --author`, SPDX/file headers, `Cargo.toml` `license`, `NOTICE`, `assets/ATTRIBUTION.md`, translation rows.
3. Set licence to `GPL-3.0-or-later` (or crate's existing GPL-compatible expression) in crate manifest, SPDX/file header, `NOTICE`, `assets/ATTRIBUTION.md`, README/licence statement, translation table.
4. Keep other copyright holders' notices intact.
5. Update [`docs/license-status.md`](license-status.md) in the same PR (inventory row, cleared ambiguities, "Next" list).
6. Verify:
   - `git grep -n -i 'MIT\|Apache-2.0' -- <converted paths>` (remaining hits must be adopted code)
   - `cargo xtask brand check`, `cargo xtask docs --check`, `cargo xtask assets`
   - `cargo deny check licenses` (if any manifest changed)
7. Open PR using [`.github/PULL_REQUEST_TEMPLATE/licence-conversion.md`](../.github/PULL_REQUEST_TEMPLATE/licence-conversion.md) (`?template=licence-conversion.md`).

## Agent rules

- Ask author once whether the code is theirs and should convert to `GPL-3.0-or-later`; stop if not holder.
- Never convert adopted third-party code or remove its notices.
- Do not invent permission or give legal advice.
- Update `docs/license-status.md` in the same PR.
- Quote author's permission verbatim in the PR; commit as them.

## Invariants

- Retain MIT text in `LICENSE` for adopted MIT modules.
- Crates with adopted Apache-2.0 code keep dual expression until separated (`docs/license-status.md` → Ambiguities).
