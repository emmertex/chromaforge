## Import, export and formats

- **Add to Apple Photos from scripts:** when an import fails partway, the command line and MCP now say which photos Photos had already added, along with the error.
  - `export.addToPhotos` replies with the error kind `photosImportFailed` and the job in `errorData`.
