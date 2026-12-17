### Backups hold your generative fills, and Library Settings can leave them out
- A backup now holds the whole `genfill/` folder: the patches of every generation for each photo, the record of each, and the Expand tool's edge fills. They can be results you paid for, and nothing rebuilds them. The copy kept before an upgrade does not take them, since an upgrade does not touch them.
- **Edit ▸ Library Settings… ▸ Include generative fills** turns this off for a library that has them in large numbers; the dialog shows what they take now. Restoring is unchanged: copy the backup's files back.
- A backup does not follow a link: a `genfill` folder that is a link to somewhere else is left out and the log says so.
