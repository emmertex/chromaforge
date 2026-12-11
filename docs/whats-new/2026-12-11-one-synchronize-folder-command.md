### One Synchronize Folder command
- `folder.sync` is gone. `folder.synchronize`, the command the Folders panel, the CLI and deep links already use,
  is the only "Synchronize Folder". When `readMetadata` isn't given, it now reads sidecars other apps changed when
  the library reads them automatically (`library.xmpPreferences autoRead`, on by default), and reports `conflicts`
  for photos changed in both places. Agents: use `folder.scanChanges` for a dry run.
