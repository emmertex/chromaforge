### Print: files are checked before they are written
- Printing to JPEG checks every page file it will write (`Print-1.jpg`, `Print-2.jpg`, …), not just the name you chose, so a page can never be numbered onto one of your originals; the check is repeated right before the files are written. Page numbers also go before the extension when a folder name has a dot.
- A PDF that could not be produced is reported as an error instead of writing an empty file.
