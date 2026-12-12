### One Synchronize Folder command
- `folder.sync` is gone. `folder.synchronize`, the command the CLI and agents use (the Folders panel's Synchronize dialog, which deep links open too, runs its own choices),
  is the only "Synchronize Folder". When `readMetadata` isn't given, it now reads sidecars other apps changed when
  the library reads them automatically (`library.xmpPreferences autoRead`, on by default), and reports `conflicts`
  for photos changed in both places (the Synchronize dialog reads only when its box is ticked, and then every update). Agents: use `folder.scanChanges` for a dry run.
