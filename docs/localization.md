# Localization

Supported UI languages (table in `crates/ui-egui/src/i18n.rs`): `en`, `zh-hans`, `zh-hant`, `ja`, `pt-br`, `es`, `de`, `ru`, `fr`, `uk`, `cs`, `it`, `ka`, `sv`, `fi`, `id`, `vi`, `pl`.
Per-language notes: [`localization-zh-hans.md`](localization-zh-hans.md), [`localization-zh-hant.md`](localization-zh-hant.md), [`localization-ja.md`](localization-ja.md), [`localization-pt-br.md`](localization-pt-br.md), [`localization-es.md`](localization-es.md), [`localization-de.md`](localization-de.md), [`localization-ru.md`](localization-ru.md), [`localization-cs.md`](localization-cs.md), [`localization-fi.md`](localization-fi.md), [`localization-ka.md`](localization-ka.md), [`localization-id.md`](localization-id.md), [`localization-vi.md`](localization-vi.md), [`localization-pl.md`](localization-pl.md).

## Adding a language

1. **Translate catalogs:** Copy `locales/ja.json` and `locales/ja-formats.json` → `locales/<code>.json` and `locales/<code>-formats.json`. Keep English keys byte-identical. Translate every string/format non-empty (coverage tests fail on missing/empty entries, except the release notes' own lines in Help ▸ What's New). `-formats.json` also holds date patterns (`{year}`, `{month} {year}`, `{weekday}, {day} {month} {year}`, …); weekdays go in plain JSON.
2. **Register in `crates/ui-egui/src/i18n.rs` (`language_table!`):**
   ```rust
   language_table! {
       En, "en";
       ZhHans, "zh-hans", "简体中文", "Hans", include_str!("../locales/zh-hans.json");
       ZhHant, "zh-hant", "繁體中文（台灣）", "Hant", include_str!("../locales/zh-hant.json");
       Ja, "ja", "日本語", "Jpan", include_str!("../locales/ja.json");
       PtBr, "pt-br", "Português (Brasil)", "Latn", include_str!("../locales/pt-br.json");
       De, "de", "Deutsch", "Latn", include_str!("../locales/de.json");
       Ru, "ru", "Русский", "Cyrl", include_str!("../locales/ru.json");
       Uk, "uk", "Українська", "Cyrl", include_str!("../locales/uk.json");
       Cs, "cs", "Čeština", "Latn", include_str!("../locales/cs.json");
       It, "it", "Italiano", "Latn", include_str!("../locales/it.json");
       Ka, "ka", "ქართული", "Geor", include_str!("../locales/ka.json");
       Fi, "fi", "Suomi", "Latn", include_str!("../locales/fi.json");
       Vi, "vi", "Tiếng Việt", "Latn", include_str!("../locales/vi.json");
   }
   ```
   Fields: variant, BCP-47 code (settings value), menu endonym, ISO 15924 script (`Latn`, `Jpan`, `Hans`, `Hant`, `Kore`, …), embedded catalog. `build.rs` auto-loads `<code>-formats.json`. Also add `app.language.<name>` to `LANGUAGE_COMMANDS`, `language_from_command` (`src/menus.rs`), and `language_commands_cover_every_language`.
3. **Glyphs & casing:** Script determines [storytold/craft-fonts](https://github.com/storytold/craft-fonts) faces (never add fonts to this repo; missing faces render boxes and test warns). `i18n::upper_first` leaves Georgian lowercase (avoids Mkhedruli → Mtavruli).
4. **Verify:** `cargo xtask ci`.

## Lookup, contexts, formats, and placeholders

- **Every language, best effort:** new on-screen text gets an entry in every catalog in the same change. A machine translation is enough; native speakers improve it later, and no one waits for their review.
- **Text looked up later:** a string kept in a table, a `match` arm or a preset and passed to `tr` elsewhere is marked where it is written, `lcc_brand::msgid("…")`, so that the source scan asks for its translations. It returns the text unchanged.
- **Background tasks:** an activity label or detail line that carries a value is a template with a catalog entry (`"Editing in {who}…"`, filled with `TaskGuard::name`), not a finished `format!` string. Agents get the English; the frontend translates the template.
- **Presentation-only:** `tr("Exposure")` / `tr_format!` fall back to English when missing. Command IDs, filenames, and user-entered metadata are never translated.
- **Contextual keys** (`"<context>|<English>"`, lowercase context, registered in `CONTEXTUAL` in `crates/ui-egui/src/i18n.rs`): override plain translation only in languages that need disambiguation (e.g. `ja`: `"smart album value|Yes": "あり"`; `sv`: `"focus|Tracking": "Spårning"`). Missing contextual entries do not fail coverage/gaps; mismatches between `CONTEXTUAL`, catalogs, and source literals fail `contextual_entries_name_a_lookup_in_the_code` or `every_contextual_lookup_is_asked_for_in_the_code`.

| Context | English | Where |
|---|---|---|
| `smart album value` | Yes, No | Yes/no smart-album rule value (Has Edits, Cropped…) |
| `book text` | Tracking | Book ▸ Type letter-spacing slider |
| `focus` | Tracking | Info panel Focus row (AF area) |
| `book graphic` | Frame | Book ▸ Background ▸ Graphic border |
| `time-lapse` | Frame | Time-lapse export dialog: Fit / Fill |
| `color wheels` | Log | Develop ▸ Primaries (Witchcraft): Color / Log switch |
| `plug-in tab` | Log | Plug-in Manager Log tab |
| `release notes` | Highlights | What's New and update notes: a release's main changes |

- **`tr_format!` (`crates/ui-egui/build.rs`):** Generates one `macro_rules!` arm per English message and checks Rust `format!` against call-site args:
  ```rust
  tr_format!("Added {n} photo{} to “{}”", if n == 1 { "" } else { "s" }, album, n = n)
  ```
  - Keep named args (`{n}`) and format specs (`{:.1}`, `{d:+}`, `{:.0}%`); reorder positional args via `{0}`, `{1}` (e.g. `"已将 {n} 张照片添加到“{1}”{0:.0}"`).
  - Consume unused English plural suffix args (`"s"` / `""`) with `{:.0}`.
  - Write literal Unicode characters (`“{}”`, `→`, `…`), never `\u{...}` / `\x...` / `\0` / `\'` escapes or `r"…"`; only `\n`, `\t`, `\"`, `\\` match JSON and Rust (`format_messages_are_spelled_as_their_macro_arms`).
- **Brand placeholders (`brand_fill` in `crates/ui-egui/src/i18n.rs`):** Never hardcode product name. Keep placeholders verbatim (no translation/transliteration/inflection):

| Placeholder | `brand.toml` field | Example key |
|---|---|---|
| `{app}` | `display_name` | `About {app}`, `{app} could not start` |
| `{cli}` | `cli_binary` | command-line hints |
| `{env}` | `env_prefix` | environment-variable hints |

## Catalog files

- There is one set: `locales/<code>.json` (plain messages) and `locales/<code>-formats.json` (format strings) under `crates/ui-egui/`. A new message goes there, in every language.
- **The build fails** on a catalog that isn't a JSON object of strings, or a JSON file in a folder inside `locales/`.
- **Formatting invariant:** Sorted by Unicode code-point order (`BTreeMap` / Python `sorted`), 2-space indent, raw UTF-8 (no `\u` escapes beyond JSON control chars), trailing `\n` (Python: `json.dumps(catalog, indent=2, ensure_ascii=False, sort_keys=True) + "\n"`).
- **Workflow:** Add keys anywhere → `cargo xtask i18n --sort` (aborts with file/key/line/col on invalid JSON or duplicate keys) → commit. Enforced by `cargo xtask i18n --check` (part of `cargo xtask ci --fast`), which also fails on a folder inside `locales/` and on a missing translation.

## Testing and previewing

```sh
cargo test -p lcc-ui-egui --lib -- i18n
CRAFT_FONTS_DIR=../craft-fonts cargo test -p lcc-ui-egui --lib -- i18n   # + glyph check
cargo test -p lcc-ui-egui --lib -- --exact i18n::tests::translation_gaps_report --nocapture
```

| Fails on | Test |
|---|---|
| Missing/empty catalog keys, table labels (commands/controls/rules), `tr_format!`, or scanned literals (excl. the release notes' bullets; their section names count) | `i18n::tests::no_language_has_translation_gaps` |
| Untranslated literal in `tr`, `tr_format!`, `crate::button::Button`, `.tip(`, `section_header`/`hint`/`row`, or `trf!` | `tests_i18n_coverage::ui_text_is_in_every_catalog` |
| English painted on any window or toured screen in Georgian, unless the test's list allows it with a reason | `tests_i18n_english::no_window_or_screen_shows_english_in_another_script` |
| Toured screens painting English where translation exists (missed `tr` on runtime/table strings) | `tests_i18n_sweep` |
| `tr_format!` written with escapes or `r"…"` | `tests_i18n_coverage::format_messages_are_spelled_as_their_macro_arms` |
| Catalog contextual key absent from `CONTEXTUAL` | `tests_i18n_coverage::contextual_entries_name_a_lookup_in_the_code` |
| `CONTEXTUAL` entry unused in source (excl. smart-album values) or source `"ctx\|en"` unlisted | `tests_i18n_coverage::every_contextual_lookup_is_asked_for_in_the_code` |
| Scanned literal, `tr_format!` or catalog key that a language lacks (the only one of these that runs on a pull request to `staging`; table labels in no catalog pass it) | `cargo xtask i18n --check` |
| Invalid JSON, duplicate key, or mismatched placeholders | `i18n::tests::catalogs_load`, `…::catalogs_agree_on_placeholders` |
| Unsorted or malformatted catalog, or a second catalog folder | `cargo xtask i18n --check` |

- `crates/ui-egui/src/i18n_scan_core.rs` (the tests' and `xtask`'s scan) inspects direct string literals, texts marked with `msgid`, and activity labels and detail lines, in every crate; runtime/table strings are caught by `tests_i18n_sweep`. `translation_gaps_report` always passes and prints untranslated What's New lines (only allowed gap).
- Preview headless or via control channel (`--control 7980`):
  ```sh
  CHROMAFORGE_LANGUAGE=zh-hans chromaforge-cli snapshot --demo --script tour.jsonl -o out.png --size 1600x1000
  # or: engine.execute {"command": "app.language.simplifiedChinese"}
  ```

## Settings & release notes

- Settings file stores BCP-47 code (never Rust enum variant). `languageSystem` marks System default; `language` then holds what it last resolved to. The desktop (`sys-locale`) and web hosts pass the system's languages to `set_default_language`; headless runs don't. `CHROMAFORGE_LANGUAGE` accepts OS locale forms (`zh_Hans`, `zh-CN`, `en_US`, `ja_JP.UTF-8`), falling back to base language.
- Help ▸ What's New shows the short bullets of `docs/changelog/` (`lcc_notes::whats_new`, joined at build time). Section names (`lcc_notes::SECTIONS`) are translated in every language; bullets are looked up by their exact text and stay English unless a catalog has them (none need to).
