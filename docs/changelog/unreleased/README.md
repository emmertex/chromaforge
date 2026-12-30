# Release-note entries

Each change a user can notice is one file here, so pull requests never edit the same file. The entry is the only text
to write: the app shows its short bullets (Help ▸ What's New, Check for Updates), and the release page shows all of it.
At release, `cargo xtask notes --release <version>` gathers the entries into `docs/changelog/<version>.md` and deletes
them.

```markdown
## Library

- **Faster grid:** scrolling a large library no longer stutters. (#123)
  - The grid keeps the rows around the view decoded. Thanks @someone.
```

- **Name:** `<YYYY-MM-DD>-<slug>.md`: the day you write it, then a few words in lowercase letters, digits and hyphens,
  e.g. `2026-12-26-faster-grid.md`. Within a section, entries are listed oldest first.
- **Content:** one `## Section` and its bullets, each on one line.
- **A bullet** is for people using the app: what they can do now, or what no longer goes wrong. At most 240 characters.
  Say "the app", not its name.
- **Detail** goes in bullets indented by two spaces under it, for the release page only: how it works, limits, numbers,
  credits. Most entries need none.
- **Issue:** end with `(#n)` if you know its number when you write the entry; leave it out otherwise. The app doesn't
  show it. Don't cite a PR, and don't make a later commit just to add a number.
- **Sections**, in the order a release lists them: Highlights, Develop, Library, Import, export and formats, Print, book
  and slideshow, Sync and sharing, Interface, Controllers, Plug-ins, AI models, Performance, Fixes, Updates and
  security, Release builds and CI, Development. The app leaves out the last two. Highlights is for the few changes a
  release is about.
- **No entry** for a change no user can notice (a refactor, a test, a document).

`cargo xtask notes --check` (part of `cargo xtask ci`) fails on an entry it can't read. It warns about an entry without a
bullet, a long bullet, an em dash in one (a test fails on that too), `{app}`, a section that isn't listed, or a file in
the former `docs/whats-new/`, which nothing shows; a release waits until the warnings are gone. `cargo xtask ci --quick`
also warns when a branch changes the manual without adding an entry.
