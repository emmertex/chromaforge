## Updater and security

- **Mac update version check:** the new bundle's `AppFullVersion` is now required (a missing or unreadable one was skipped, so a prerelease could pass for the release), and the short version the check expects follows the packaging's own rule; a test renders the real `Info.plist.in` with the packaging's renderer and checks it.
