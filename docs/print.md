# Printing

UI: `crates/ui-egui/src/print_ui.rs`; backend: `crates/print`; layout: `crates/layout`. Outputs PDF, JPEG, IPP/IPPS (CUPS on Linux/macOS), or Windows Print Spooler (`lcc-winspool`, GDI).

## One print path (#2065)

The Print module is the only print implementation; the File ▸ Print dialog that came in with upstream merges (`crates/engine/src/print/`, `print_color.rs`, `print_pdf.rs`, the `print.set`/`print.cell.*`/`print.exportPdf`/`print.template.*` commands, `print_view.rs`) is gone.

| Entry point | Does |
|---|---|
| `dialog.print` (File ▸ Print… / Printer…, Print ▸ Print…, ⌘P) | Outside the module: `module.print`. In it: `printui.print` (the Print button: printer or file per Print Job). |
| `app.print` (Print to PDF) | `printui.print {destination: "pdf", path?}`; the module's own destination is left alone. |
| `printui.print` / `printui.printOne` | `{destination?, printer?, path?, ids?, confirmReview?, spill?}`. In order: the job is laid out, a printer address is checked, the job is refused if this computer can't hold it (`resourceLimit`), a large one waits for `confirmReview` (`needsConfirmation`), and only then is a file name asked for. |
| `print.render` (headless, `crates/engine/src/creations.rs`) | Built-in layout template or layout JSON → JPEG/PNG pages or vector PDF, told by the path: `.pdf`, `.png`, `.jpg`/`.jpeg`/`.jpe` or no extension (JPEG); any other extension is refused. `bleed`, `guides` and `cropMarks` take only `true` or `false`. A saved book's layout is drawn with the book's placement (`lcc_book::layoutdoc::render_layout`), and the warnings name the captions, page text and page numbers it leaves to `book.export`. `dpi` is a positive number: JPEG/PNG refuse more than 2400 before rendering anything, a PDF clamps it to 36–1200. A multi-page JPEG/PNG gets `-001`, `-002`… before the extension (`creations::numbered_page_path`, the one numbering rule; the Print module's JPEG destination uses it with `-1` and a default `.jpg`) and every page file is checked against the originals before the first is written. `cropMarks` (PDF only) always applies: the call has no print settings, so the page is a Single Image. Reply `{pages: [...], warnings}`. |
| `export.contactSheet` (headless; File ▸ More Exports ▸ Contact Sheet PDF…) | `ContactSheetOptions` (`paper` = any `lcc_print::job::PAPERS` key or customary name, `landscape`, `columns` 1–8, `rows` 1–10, `captions`) → Single Image / Contact Sheet `PrintSettings` (9 pt gutters, `{Filename}` photo info, 150 ppi) → `lcc_print::output::to_pdf`. Any other parameter is refused with a pointer to the module. |
| `print.template.import` | Always fails: `.lcprint` files (the old dialog's templates) are unsupported; dropping one on the window says the same and imports nothing. |

Saved dialog templates in a library's `prefs.json` (`printTemplates`, `printTemplateFolders`) are not used by the Print module, but are kept as read and written back unchanged (an older version still finds them). While the shared store (`Library Store/shared.json`) holds the settings, the lists of every library that joins it are merged into the store's by name: the same template once (names compared as written, a trailing number such as " 2" ignored), a name clash ignoring ASCII case kept as "name 2", folders once ignoring case, new ones after the existing ones in file order, at most 2000 entries per list (`store.mergeLibraries` and `store.gatherPresets` say how many were left out: `printEntriesLeftOut`; the library's own file keeps them until it keeps its own copy). The templates count among the presets a merge adds; the folders do not.

Not carried over from the old dialog: Auto Layout (Picture Package packing covers part of it), New Page (a Custom Package keeps the pages it has, as from an imported Lightroom Saved Print; cells are edited on the page the preview shows, `printui.cell` too), Export Template to a file (templates live in `print.json`), the Page Grid overlay (Snap ▸ Grid draws its own grid on a Custom Package), *Managed by Printer (Adobe RGB)* (pick an ICC profile for a wide gamut), the 2×2, 3.5×5, 4×5 and 3×3 cell presets (cells can be sized by hand), and *pt* in the Units picker (`printui.guides {units: "pt"}` still takes it).

## Layout features

- **Papers:** `lcc_print::job::PAPERS` (US, ISO A, photo sizes and the Japanese L判, 2L判, KG判, はがき, 往復はがき, 六切, 四切, 名刺; `paper()` also takes the customary names).
- **Crop Marks** (Single Image / Contact Sheet): in a saved PDF, trim marks around the page, which grows to hold them and the bleed. A printer job stays the paper's size (`PrintSettings::for_paper`): 9 pt marks, 2 pt off each picture corner, drawn as cells, and no bleed; marks cut off at the paper's edge are warned about. JPEG files have none (warned). The preview places a saved PDF's marks as the PDF does (`output::MARK_OFFSET`, `MARK_LENGTH`), shrinking the sheet to keep them in view.
- **Photo Info** lines are `0.2 + 1.6` font sizes under each photo. A grid reserves the room; packages don't, and `PrintSettings::captions_crowded` flags a line that runs into a photo, the footer or off the paper (preview and output warnings).
- **Cut Guides** (Picture and Custom Package, `options.cutGuides`: `off`, `lines`, `cropMarks`): graphic cells added by `PrintSettings::build` under every other cell, black (white on a dark page). Lines run along every photo edge across the page and show in the gaps; crop marks sit outside each photo corner. Preview, PDF and JPEG draw the same cells.
- **Snap** (Guides panel, `printui.guides {snap: off|cells|grid, gridSize, unit?}`, persisted in `print.json`): Custom Package cells snap while dragged or resized to page edges, margins, centre lines, guides and other cells (`cells`, default) or to a grid every `gridSize` from the margins' top-left corner (`lcc_layout::snap::SnapTargets::grid`, at most 4,002 lines per axis: 4,000 steps, the first line and the far edge). The grid is drawn on a Custom Package while Guides are shown (and only when its lines are at least 4 pixels apart). `printui.guides {gridSize}` is in the panel's units, or in `unit` (`in`, `cm`, `mm`, `pt`) when given; the size must come to 1–720 pt. `printui.state` and `print.json` report and store it in points (`guides.gridSizeUnit: "pt"`), so send `{gridSize: <reported>, unit: "pt"}` to put it back. A call with any part refused changes none of its parts: a `gridSize` outside 1–720 pt (the limits hold in any `unit`, to a thousandth of a point), a flag (`show`, `rulers`, `margins`, `cells`, `bleed`, `dimensions`) that is not `true`/`false`, an unknown `units`, `snap` or `unit`, and a `unit` without a `gridSize` are refused; a key the command does not know is ignored. Without `unit`, a `gridSize` is in the call's `units`, else in the units the panel shows.

## Persistence (`Chromaforge/print.json`)

Stores a format `version` (1), user templates, active print settings/template, chosen printer URI, CUPS server, `trustedCertificates`, `trustOnFirstUse`, `units`, `snap`, `gridSize`, `guides` (the panel's switches) and `infoOverlay`. Updated on `printui.*` commands or panel slider/control release; opening writes nothing.

Nothing in the file is lost by a version that can't read it:

- Top-level keys and keys of a template entry it doesn't know are written back.
- Template and certificate entries it can't read are written back as they were. Certificates past 500, and those that can't be used, are kept in the file and not used. The window warns; no copy is made, as nothing is lost.
- When writing would lose something (damaged JSON, an unknown value or an unknown key inside `settings`, a later `version`), the file as it was is copied to `print-unread.json` (`print-unread-2.json`…) before it is first rewritten; if no copy can be made it isn't rewritten. The window shows a warning and `printui.state` reports `storeWarning`.
- A file that can't be read at all (not a plain file, over 64 MiB, a read error) is never written over; changes aren't saved (`saveError`).
- Every template in the file is loaded. A name shared with another template (ignoring case) or with a built-in gets a number, so each can be applied.

`printui.set {settings}` merges a partial settings object (`PrintSettings::patched`) and refuses a key the settings don't have, `page.background` set to something other than `options.background` (which replaces it), and a JPEG quality outside 1–100. Saved files are read leniently (`from_json`), as before.

## Built-in templates and Saved Prints

One set of print templates, `lcc_print::job::builtin_templates`: the panel lists it, and `layout.templates`, `print.render` and `creation.save` use the same names. `lcc_layout::builtin_templates` holds only the book, slideshow and web ones.

A Saved Print made from the module's settings (`printui.saveCreation`, `creation.save {kind: "print", settings, ids}` or with a print template, and the Lightroom import) stores those settings and its photos, not pages: `print.render` builds the pages from them (`{document, ids}` with the document `creation.get` gives). `creation.update` takes `{id, settings, ids?}`; a document with both `settings` and `pages`, or pages alone for a print that has settings, is refused. A print saved by an earlier version holds both: `creation.get` leaves its pages out, and the next save drops them. A print made from a layout document without settings is its pages, as before.

## Command arguments and templates

- An argument of the wrong type is refused (`landscape`, `on`, `page`, `delta`, `paper`, `media`, `uri`, `fingerprint`, `server`, `printer`, `path`, `remove`): none falls back to the current value or printer. `pageSetup` takes `paper` or `media`, not both, and a refused paper changes nothing. `cell {remove: true}` needs `index`. `page` and `delta` stop at the first and last page.
- A new template name is 1–80 characters without control characters and not a built-in's; at most 500 user templates are added. Names are matched ignoring case: `printui.saveTemplate {name, folder?, replace?}` refuses a name that is one of the person's templates unless `replace: true` (the stored spelling stays), as `slideshow.saveTemplate` does; the panel's **+** asks for that only when the name is the applied template's.

## IPP Discovery, Media & Driver Options

- `printui.media {uri}` drops the paper sizes and options of the printer before, then (not for a Windows printer name, which the spooler handles) queries IPP `Get-Printer-Attributes`:
  - Paper sizes: `media-col-database`, fallback `media-supported` PWG names (`custom_min_`/`custom_max_` limits are not paper); `printui.pageSetup {media}` accepts printer names or self-describing PWG names (e.g. `iso_a5_148x210mm`) and clamps page margins to printer's unprintable margins.
  - Margins are the bordered ones: of a paper listed both borderless and bordered, the bordered entry; of `media-*-margin-supported`, the smallest above 0 (no job asks to be borderless). A printer that reports none leaves the layout's margins.
  - Options: `media-type-supported`, `media-source-supported`, `media-col-default`, `print-quality-supported`/`-default` (3 Draft, 4 Normal, 5 High), `sides-supported`/`-default`.
- `printui.driver {mediaType, mediaSource, printQuality, sides}` (`null` = printer default) persists in `settings.job.driver`. Sent as `media-col {media-type, media-source}`, `print-quality`, `sides` (PWG 5100.7). Unsupported options are omitted with warning in `last.warnings`; keywords with spaces or control chars are never sent.

## Sending Jobs (`lcc_print::send::send_to_printer`)

- `printui.print {destination: "printer"}` queries `Get-Printer-Attributes` for supported formats: sends single PDF or 1 JPEG job per page if JPEG-only (error if neither). A printer that lists no formats is sent PDF, as is one that can't be asked (with a warning); an untrusted certificate stops the job before anything is rendered. `submit_document` (plug-ins) decides the same way.
- Sends `copies` (`settings.job.copies`, 1–999) and, when the printer lists a paper within 1 mm of the page, `media-col {media-size}` in hundredths of mm, short side first. Otherwise a warning says the printer chooses the paper.
- A JPEG print is one job per page, named `title (i/n)` (names are cut to 255 bytes, with a warning); with copies > 1 they are not collated (warned). A page refused part way says which jobs the printer already has.
- A status of `successful-ok-ignored-or-substituted-attributes` (or an unsupported-attributes group) is a warning naming what was ignored.
- Polls `Get-Job-Attributes` of every job, up to 20 s in all: any aborted/canceled → error; `printui.state` → `last.state` holds `completed`, `pending`, or `processing`.
- Both `ipp://` and `ipps://` are `lcc-net` POSTs (30 s without progress ends one; replies are capped at 16 MiB and 200,000 values). A URI without a port means 631, `http://` and `https://` too.

## Encrypted Printing (`ipps://`, `https://`, RFC 7472)

Uses `lcc-net` (pure-Rust `rustls`). Certificate trusted iff:
1. Chains to Mozilla roots,
2. SHA-256 fingerprint previously trusted for `host:port`, or
3. `printui.trustOnFirstUse {on: true}` and no prior fingerprint pinned for `host:port` (TOFU; key changes still fail).
- Unknown/changed certs fail with `PrintError::UntrustedCertificate` (exposes SHA-256 fingerprint).
- `printui.trustCertificate {fingerprint?, uri?}` pins refused fingerprint (or given fingerprint); verification is never disabled.

## Colour Management, Print Adjustment & 16-bit

`settings.job.color` (`lcc_print::color`):
- **Profile:** *Managed by Printer* (default, sends sRGB) or RGB/grey ICC profile via `printui.profile {path}` (`null` resets; `{}` opens dialog; soft-proof profile offered). CMYK profiles refused (soft-proof only). 33³ LUT via `moxcms` (`lcc_codecs::printer`); PDF tags images (`ICCBased`) + `OutputIntent`; JPEG embeds profile.
- **Intent:** Perceptual or Relative Colorimetric (with **Black Point Compensation**, on by default).
- **Print Adjustment:** Brightness & Contrast (−100..100), print-only (power curve / S-curve blend keeping black/white fixed), applied after print sharpening and before ICC profile.
- **What is converted:** photos, page colour, borders, shapes and text, in PDF, JPEG and Windows spooler output alike: the whole page is read as being in the profile (a JPEG's tag, a PDF's output intent).
- **16 Bit Output:** 16-bit Flate images in PDF/PDF-IPP jobs; JPEG/JPEG-only printers fall back to 8-bit with warning, as does a photo with no 16-bit render in a PDF. Photos inside a PDF are JPEG (quality 80 or better) otherwise.

## Windows Print Spooler (`lcc-winspool`)

- Printer names (`\\server\printer` or plain name) use GDI spooler; Find Printers lists system printers (default first) above CUPS/IPP. Off-Windows non-URI names fail asking for `ipp://`.
- Renders 8-bit sRGB (or printer profile RGB; disable driver colour management), centred/scaled to physical page with paper size, orientation, and copies. The driver's answer is read back: fewer copies or another orientation than asked is a warning, and so is paper more than 3 mm from the layout's on a side (pages are scaled to fit). IPP options and job-state polling unavailable.
- Tested against Microsoft Print to PDF (`a_contact_sheet_prints_through_the_windows_spooler`, `crates/winspool/src/tests.rs`).

## Testing

- **Virtual IPP (`cargo xtask ci`):** `lcc_print::testprinter::TestPrinter` (`127.0.0.1`) implements `Get-Printer-Attributes`, `Print-Job`, `Get-Job-Attributes` with options/margins/copies/JPEG fallback/aborts (`virtual_*` in `crates/print/src/tests.rs`, `print_ui::tests`, `tests_ipps.rs` with rustls TLS front for TOFU/fingerprint/rotation).
- **CUPS CI (`.github/workflows/print.yml`):** runs `cups_test_printer_receives_a_job` against `CHROMAFORGE_CUPS_TEST_PRINTER` (skips if unset; prefix matches `brand.toml` `env_prefix`). Local Debian/Ubuntu setup:
```sh
sudo apt-get install cups printer-driver-cups-pdf
sudo lpadmin -p PDF -E -v cups-pdf:/ -m lsb/usr/cups-pdf/CUPS-PDF_opt.ppd
CHROMAFORGE_CUPS_TEST_PRINTER=ipp://localhost:631/printers/PDF cargo test -p lcc-print cups_test_printer
ls ~/PDF/ /var/spool/cups-pdf/*/
```

## Renders on disk (`spill`)

A job too large for memory is refused with `resourceLimit`. Where keeping its renders in scratch files would let this computer do it, `errorData.advice` carries `{kind: "useDisk", scratchBytes, freeBytes}`, and running the same call with `spill: true` does so (printing, the contact sheet and `print.render` to PDF). `spill` is ignored for a job that fits in memory. Asked for where the disk would do but hasn't the room, the refusal is the same `resourceLimit`, with `{kind: "freeDiskSpace", neededBytes, freeBytes}` in its advice.

- **Offered only** for 8-bit output whose pages are made one at a time (PDF, JPEG, a printer), when the need on disk is below the need in memory and fits, and the cache folder's disk has the scratch space and 1 GiB besides. `lcc_engine::creations::spill_need` is the figure: the renders being made or read at once, each photo's picture as a PDF keeps it, and the pages.
- **What is on disk:** one raw RGBA file a photo, already sharpened and colour-converted, in a folder for the job under `<cache>/spill` (`lcc_brand::cache_dir`), readable by this user only. Never in the library. Not in the system's temporary folder, which on many Linux systems is held in memory.
- **Cleanup:** the folder is removed when the job returns: done, failed or cancelled. A process that exits or is killed while a job runs leaves its folder; the desktop app at its next start, and any later spill before it counts the free space, remove every folder no running job holds locked.
- **Failure:** a file that can't be read back stops the job with nothing written or sent; it never prints as an empty slot.

