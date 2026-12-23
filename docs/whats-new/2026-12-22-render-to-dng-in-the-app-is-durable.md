### Render to DNG in the app is synced to disk
- Render to DNG run in the app now writes each DNG as the command does: synced to disk and read back before it is added to the library. A crash or power cut right after a render could leave a library photo with a damaged file before.
