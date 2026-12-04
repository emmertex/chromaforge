### Export-preset commands refuse a wrong-typed `dryRun` or `names`

- `export.importPresets` with a `dryRun` that is not `true` or `false` (the text `"true"`, a number) used to run the import for real; it is now refused with a message naming `dryRun`, and nothing is read or written. `export.exportPresets` with a `names` that is not a list of preset names (a single name, a number, a list with a non-text entry) used to export every preset or drop the odd entry; it is now refused too. A missing or `null` `dryRun` and `names` mean what they did: a real import, every preset.
- An import from a folder now says what its walk left out: folders it could not list and a walk cut at its depth or entry limit each get a line in the report's failed rows, naming the folder.
