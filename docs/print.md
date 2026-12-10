# Printing

UI: `crates/ui-egui/src/print_ui.rs`; backend: `crates/print`; layout: `crates/layout`. Outputs PDF, JPEG, IPP/IPPS (CUPS on Linux/macOS), or Windows Print Spooler (`lcc-winspool`, GDI).

## Persistence (`Chromaforge/print.json`)

Stores user templates, active print settings/template, chosen printer URI, CUPS server, `trustedCertificates`, `trustOnFirstUse`. Updated on `printui.*` commands or panel slider/control release. Damaged file is logged and ignored (resets to default template).

## IPP Discovery, Media & Driver Options

- `printui.media {uri}` queries IPP `Get-Printer-Attributes`:
  - Paper sizes: `media-col-database`, fallback `media-supported` PWG names; `printui.pageSetup {media}` accepts printer names or self-describing PWG names (e.g. `iso_a5_148x210mm`) and clamps page margins to printer's unprintable margins.
  - Options: `media-type-supported`, `media-source-supported`, `media-col-default`, `print-quality-supported`/`-default` (3 Draft, 4 Normal, 5 High), `sides-supported`/`-default`.
- `printui.driver {mediaType, mediaSource, printQuality, sides}` (`null` = printer default) persists in `settings.job.driver`. Sent as `media-col {media-type, media-source}`, `print-quality`, `sides` (PWG 5100.7). Unsupported options are omitted with warning in `last.warnings`; keywords with spaces or control chars are never sent.

## Sending Jobs (`lcc_print::send::send_to_printer`)

- `printui.print {destination: "printer"}` queries `Get-Printer-Attributes` for supported formats: sends single PDF or 1 JPEG job per page if JPEG-only (error if neither).
- Sends `copies` (`settings.job.copies`, 1–999).
- Polls `Get-Job-Attributes` up to 20 s: aborted/canceled → error; `printui.state` → `last.state` holds `completed`, `pending`, or `processing`.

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
- **16 Bit Output:** 16-bit Flate images in PDF/PDF-IPP jobs; JPEG/JPEG-only printers fall back to 8-bit with warning.

## Windows Print Spooler (`lcc-winspool`)

- Printer names (`\\server\printer` or plain name) use GDI spooler; Find Printers lists system printers (default first) above CUPS/IPP. Off-Windows non-URI names fail asking for `ipp://`.
- Renders 8-bit sRGB (or printer profile RGB; disable driver colour management), centred/scaled to physical page with paper size, orientation, and copies. Driver paper refusal falls back to driver's paper scaled-to-fit with warning. IPP options and job-state polling unavailable.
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
