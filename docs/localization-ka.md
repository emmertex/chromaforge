# The app in Georgian

- **Activation:** **Edit → Language → ქართული** or **Settings → General → Language** (`language: "ka"` in `ui.json`, command `app.language.georgian`). `CHROMAFORGE_LANGUAGE` accepts `ka`, `ka-GE`, `ka_GE.UTF-8` (saved as `ka`). Follows the OS language only while System default is chosen.
- **Coverage:** all existing catalog keys + all command/slider labels (menus, shortcuts, library, editing, crop, masks, people, import/export, settings, built-in presets/profiles, history, versions, date headings, status, smart-album rule editor, unsaved-changes dialog). Written from English label meanings without proprietary translation resources.
- **Untranslated:** What's New release notes, lower-layer technical errors, file names, command IDs, template placeholders, user-named albums/presets/metadata, SAM 3 descriptions.

## Script & fonts

- Mkhedruli is unicameral: `i18n::upper_first` leaves Georgian unchanged; Mtavruli is never used.
- Commands use verbal nouns; counts are noun-first (`იმპორტირებულია ფოტო: 3`) with English plural suffixes dropped via `{:.0}`.
- Dates: `{weekday}, {day:02}.{month:02}.{year}` (`კვირა, 20.09.2026`), months `09.2026`.
- Font: Inter lacks Georgian; UI uses `craft-fonts` Noto Sans Georgian (`Geor`). Desktop release builds embed it; WASM builds keep it when `CRAFT_FONTS_DIR` is set (`crates/engine/build.rs`), while release web builds currently lack `craft-fonts` (renders boxes without `CRAFT_FONTS_DIR`).

## Terminology (align additions with shared upstream Georgian glossary)

| Source | Georgian |
|---|---|
| Library / Develop | ბიბლიოთეკა / დამუშავება |
| File / Edit / View | ფაილი / რედაქტირება / ხედი |
| Settings / General / Language | პარამეტრები / ზოგადი / ენა |
| Import / Export | იმპორტი / ექსპორტი |
| Photos / Albums / Folders | ფოტოები / ალბომები / საქაღალდეები |
| Smart Album | სმარტ-ალბომი |
| Crop | ჩამოჭრა |
| Masks / Masking | ნიღბები / ნიღბვა |
| Heal / Remove | აღდგენა / მოშორება |
| Presets / Profile | პრესეტები / პროფილი |
| History / Versions | ისტორია / ვერსიები |
| Light / Color / Effects / Detail | სინათლე / ფერი / ეფექტები / დეტალი |
| Exposure / Contrast | ექსპოზიცია / კონტრასტი |
| Highlights / Shadows | ღია ტონები / ჩრდილები |
| Whites / Blacks | თეთრები / შავები |
| Texture / Clarity / Dehaze | ტექსტურა / სიცხადე / ბურუსის მოცილება |
| Vibrance / Saturation | სიხალასე / გაჯერება |
| Hue / Luminance | ფერის ტონი / სიკაშკაშე |
| Tint | ტონირება |
| Tone Curve / Color Grading | ტონალური მრუდი / ფერის გრადაცია |
| Sharpening / Noise Reduction | გამკვეთრება / ხმაურის შემცირება |
| Lens Corrections / Geometry | ობიექტივის კორექციები / გეომეტრია |
| Vignette / Grain | ვინიეტი / მარცვლოვნება |
| Feather / Threshold | კიდეების შერბილება / ზღვარი |
| Rating / Flag / Keywords | შეფასება / დროშა / საკვანძო სიტყვები |
| Reset / Revert | ჩამოყრა / წინა ვერსიაზე დაბრუნება |
| Undo / Redo | დაბრუნება / გამეორება |

## Maintenance & checks

- **Files:** `crates/ui-egui/locales/ka.json` (2,719 entries), `ka-formats.json` (249 entries). Rust validates placeholders at build time.

```sh
cargo test -p lcc-ui-egui i18n::tests -- --nocapture
CHROMAFORGE_LANGUAGE=ka chromaforge-cli snapshot --demo -o georgian.png --size 1600x1000
```

- Tests verify placeholders, menu/control switching, persistence, `ka` locale tags, dates, and lowercase preservation. `i18n::tests::translation_gaps_report` lists missing strings. See [localization.md](localization.md).
