# Localization parity

Gap to `full` per interface language. Maintenance: [localization.md](localization.md). Per-language docs: [zh-hans](localization-zh-hans.md), [zh-hant](localization-zh-hant.md), [ja](localization-ja.md), [pt-br](localization-pt-br.md), [es](localization-es.md), [de](localization-de.md), [ru](localization-ru.md), [fi](localization-fi.md), [ka](localization-ka.md), [id](localization-id.md), [vi](localization-vi.md), [pl](localization-pl.md).

## Target & measurement (2026-11-09)

- **Lightroom 9.6 target (16 `.lproj` locales):** `en`, `de`, `es`, `fr`, `it`, `ja`, `ko`, `nb`, `nl`, `pl`, `pt-br`, `ru`, `sv`, `th`, `zh-hans`, `zh-hant`. (`hi`, `ar`, `id`, `vi` are beyond target.)
- **Measure command:**
  ```sh
  cargo test -p lcc-ui-egui --lib -- --exact i18n::tests::translation_gaps_report --nocapture
  ```
- **Interface messages:** `5,297` plain + `551` format keys (all catalogs + `locales/fork/` overlays excl. contextual keys like `focus|Tracking`, table labels, `tr_format!`, and source literals scanned by `crates/ui-egui/src/i18n_scan.rs`). Enforced non-missing by CI tests since `2026-11-09`.
- **Help ▸ What's New:** `3,622` lines counted separately; not test-enforced.
- **Counted as translated:** any non-empty value (incl. English loanwords like `ISO`, `OK`, `Log`). Lower-crate errors and un-toured runtime strings (`tests_i18n_sweep`) are excluded from counts.
- **Script support:** `language_table!` in `crates/ui-egui/src/i18n.rs` lists `Latn`, `Cyrl`, `Hans`, `Hant`, `Jpan` only. `egui` lacks RTL layout and complex-script shaping (Arabic/Devanagari).
- **German address:** informal *du* ("Wähle ein Foto", "Dein Name"), never *Sie*.

## Twelve key languages

| # | Language | Code | UI strings | Dialogs / tooltips / help | Script support | Native review | Status | To `full` |
|---|---|---|---|---|---|---|---|---:|
| 1 | English | `en` | all (source) | all; What's New & shortcut sheet; no full manual | Latin (Inter) | n/a | **full** | 0 h |
| 2 | Simplified Chinese | `zh-hans` | 5,297 + 551 fmt; WN 208/3,622 | menus, panels, dialogs, presets, profiles, dates; lower errors English | Hans (`craft-fonts` Noto Sans CJK SC); winit IME; no vertical UI text | no (community edits) | partial | 2–4 h |
| 3 | Spanish | `es` | 5,297 + 551 fmt; WN 208/3,622 | as `zh-hans` | Latin | no (community edits) | partial | 2–4 h |
| 4 | Hindi | `hi` | 0 (0%) | none | **Devanagari shaping missing** (egui) | no | none (not in target) | 50–90 h (shaping 25–50 h, shared w/ `ar`) |
| 5 | Arabic | `ar` | 0 (0%) | none | **RTL & Arabic shaping missing** | no | none (not in target) | 60–110 h (RTL 30–50 h + shaping, shared w/ `hi`) |
| 6 | French | `fr` | 5,297 + 551 fmt; WN 1,103/3,622 | as `zh-hans` | Latin | no (community edits) | partial | 2–4 h |
| 7 | Portuguese (Brazil) | `pt-br` | 5,297 + 551 fmt; WN 208/3,622 | as `zh-hans` | Latin | no (community edits) | partial | 2–4 h |
| 8 | Indonesian | `id` | 5,297 + 551 fmt; WN 30/3,622 | as `zh-hans` | Latin (Inter) | no (agent-written; pending) | partial (not in target) | 2–4 h (native review, lower errors) |
| 9 | Japanese | `ja` | 5,297 + 551 fmt; WN 208/3,622 | as `zh-hans`; vertical export watermarks | Jpan (`craft-fonts` BIZ UDPGothic / UDMincho); winit IME | no (community edits) | partial | 2–4 h |
| 10 | German | `de` | 5,297 + 551 fmt; WN 1,069/3,622 | as `zh-hans`; WN translated line-by-line | Latin | partly (2026-10-24: UI + fmt agent + native spot-check; WN unreviewed) | partial | 1–2 h (WN review, lower errors) |
| 11 | Korean | `ko` | 0 (0%) | none | **no Hangul face** (needs non-Adobe OFL face in `craft-fonts`; Noto CJK Chinese-only) | no | none | 14–22 h |
| 12 | Vietnamese | `vi` | 5,297 + 551 fmt; WN 207/3,622 | menus, panels, dialogs, presets, profiles, dates, fmt; lower errors English | Latin stacked diacritics (Inter) | no (community) | partial (catalog complete; lower errors English) | 1–3 h |

## Other shipped languages (9)

| Language | Code | UI strings | Script | Native review | Status | To `full` |
|---|---|---|---|---|---|---:|
| Traditional Chinese (Taiwan) | `zh-hant` | 5,297 + 551 fmt; WN 208/3,622 | Hant (uses SC face until TC face in `craft-fonts`) | no (community edits) | partial | 4–8 h (incl. font) |
| Russian | `ru` | 5,297 + 551 fmt; WN 208/3,622 | Cyrillic (Inter) | no (community edits) | partial | 2–4 h |
| Ukrainian | `uk` | 5,297 + 551 fmt; WN 208/3,622 | Cyrillic (Inter) | no (community edits) | partial (lower errors English) | 2–4 h |
| Italian | `it` | 5,297 + 551 fmt; WN 52/3,622 | Latin (Inter) | partly (agent + native fixes & 2026-10-15 additions) | partial (lower errors English) | 3–5 h |
| Georgian | `ka` | 5,297 + 551 fmt; WN 695/3,622 | Geor (no `craft-fonts` face yet → boxes) | yes (native) | partial (lower errors English) | 2–4 h (+ face) |
| Finnish | `fi` | 5,297 + 551 fmt; WN 29/3,622 | Latin (Inter) | yes (agent + `@roopeg`) | partial (lower errors English) | 3–5 h |
| Polish | `pl` | 5,297 + 551 fmt; WN 207/3,622 | Latin (Inter) | no (AI-drafted + native follow-up) | partial (lower errors English) | 2–4 h (native review) |
| Czech | `cs` | 5,297 + 551 fmt; WN 30/3,622 | Latin (Inter) | no (agent-written) | partial (lower errors English) | 2–4 h (native review) |
| Swedish | `sv` | 5,297 + 551 fmt; WN 207/3,622 | Latin (Inter) | no (agent-written) | partial (lower errors English) | 2–4 h (native review) |

Missing target languages: `ko`, `nl`, `nb`, `th` (~10–16 h per Latin language; `th` +20–35 h above shaping for line-breaking without spaces).

## Shared prerequisites & totals

- **Lower-layer error IDs (~12–20 h):** route catalog/raw/codecs/engine errors via translatable IDs; UI branches on `lcc_engine::ErrorKind` or `cancelled` flags (#1046), never message text.
- **Literal coverage enforcement:** done `2026-11-09` (`i18n_scan.rs` + `tests_i18n_sweep`).
- **In-app help index (~4–8 h):** translatable help beyond What's New and shortcut sheet.
- **Native-speaker reviews:** human-only pass.
- **Totals:** shipped non-English catalogs to `full` ~55–90 h (shared work counted once, ~20–35 h; 2026-10-23 estimate was for 10 catalogs, 17 shipped); 5 missing key languages ~145–255 h; remaining target (`nl`, `nb`, `th`) +~30–55 h.
