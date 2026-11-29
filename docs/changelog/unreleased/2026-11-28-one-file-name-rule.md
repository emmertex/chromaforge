## Import, export and formats

- **One rule for file names:** exports, Rename Photos, import folders and Edit In each cleaned names their own way. They now share one rule: path separators, `: * ? " < > |` and control characters are replaced, leading and trailing dots and spaces are dropped, and a Windows device name such as `CON` is changed. So a title like `.hidden` no longer exports a hidden file, Rename Photos and import folders no longer make a `CON` that Windows can't open, and Edit In no longer keeps a `:` or `?` from its template.
