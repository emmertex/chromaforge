## Import, export and formats

- **Long export file names:** a file name built from a long `{title}`, `{creator}` or `{folder}` is cut at a whole character to fit a file system's 255 bytes and the export reports the cut, instead of failing at write time with "File name too long". Rename Photos and import folders use the same rule; an export subfolder over 255 bytes is refused.
