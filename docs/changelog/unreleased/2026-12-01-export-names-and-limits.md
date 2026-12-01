## Import, export and formats

- **Long export file names:** a file name built from a long `{title}`, `{creator}` or `{folder}` is cut at a whole character to fit a file system's 255 bytes and the export reports the cut, instead of failing at write time with "File name too long". Rename Photos and import folders use the same rule; an export subfolder over 255 bytes is refused.
- **WebP size limit:** a WebP export larger than the format takes (16,383 px a side lossy, 16,384 lossless) is refused before it renders, naming the size, instead of failing after the render. The manual's 65,535 px limit now says WebP is the exception.
- **Export option ranges:** start number, resolution, file-size limit and size now have one set of accepted ranges shared by the Export dialog, `app.export` validation, preset loading and the Lightroom preset importer. The dialog's start number takes 0 to 999,999 (it stopped at 9,999); a start number of 0 numbers from 1 like 1.
