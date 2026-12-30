## Library

- **Add to My Photos is gone:** use Import to bring browsed photos into the catalog. Importing one that has virtual copies brings every copy.
  - Import is the way to add browsed photos to the catalog. The Add button above a Local folder's photos, "Add to My Photos…" in a Local folder's menu and "Add to My Photos First" under Add to Collection are removed.
  - Messages about Local photos that said to add them first now say to import them.
  - Scripts: `photo.addToLibrary` is removed. Use `library.import` with the files' paths.
  - Importing a browsed photo that has virtual copies now brings the original and every copy into the catalog.
