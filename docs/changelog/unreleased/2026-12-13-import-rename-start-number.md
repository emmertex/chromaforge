## Import

- **Import numbering start:** the import dialog's Rename row has a **Start at** field for the `{seq}` number (1 to 999,999; the engine's `renameStart`). After an import that renamed files it holds the next number: the highest one given out plus one, so a file skipped as a duplicate takes none; a cancelled import or one that added nothing leaves it as it was, and an import preset does not carry it. `library.import` reports it as `renameNext`.
