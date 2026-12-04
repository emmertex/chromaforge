## Fixes

- **Export-preset commands no longer guess at a wrong-typed parameter:** `export.importPresets` ran a real import when `dryRun` was not a boolean (a script's `"true"`), and `export.exportPresets` exported every preset when `names` was not a list, or silently dropped a non-text entry of it. A wrong-typed `dryRun`, `names` or `paths` (or a non-text entry in a list) is now an error naming the parameter and the type it needs, with nothing read or written; missing and `null` keep their meaning.
