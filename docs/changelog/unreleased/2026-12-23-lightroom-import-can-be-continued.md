## Import, export and formats

- **A Lightroom import that stops can be continued, taken back or kept as it is:** what came in is saved as it goes, and a photo or collection the library refuses no longer ends the import.
  - It can stop because you cancel it, the drive is full, the app quits or crashes, or the library refuses a record. A library that opens with an unfinished import asks about it.
  - Before an import is taken back, the app shows what would be removed and how many photos have changed since.
  - What was left out or changed on the way is listed in a file in the library folder.
  - The library no longer keeps a copy of the Lightroom catalog's settings that have no equivalent here (`Interop/lightroom-import-*.lca`): keep your Lightroom catalog if you may want them.
  - An import into a library folder is no longer an Undo step. Capture One catalogs, and sessions without a library folder, are imported in one step as before.
  - **Scripts:** `library.importLightroom` takes `onInterrupted`, `onRejected` and `skipRecord`; `library.startOverImport` and `library.forgetImport` are new. An import into a library folder never reads the originals itself (run `library.readOriginals` until `originalsToRead` is 0, once the import is over) and returns a new result; one with `updateExisting` needs `confirmImport`, and one that stops is an error of the kind `importStopped`.
