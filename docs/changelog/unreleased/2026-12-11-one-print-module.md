## Interface

- **One way to print:** File ▸ Print… (⌘P) and Print to PDF now go through the Print module, and the separate Print dialog is gone (#2065). The module gains the dialog's extras: Cut Guides (lines or crop marks) for Picture and Custom Packages, grid snapping for Custom Package cells, and the Japanese paper sizes. Contact Sheet PDF (`export.contactSheet`) is rendered by the Print module's contact sheet layout. Print-dialog templates and `.lcprint` files are no longer read; `print.template.import` and dropping an `.lcprint` say what to do instead.
