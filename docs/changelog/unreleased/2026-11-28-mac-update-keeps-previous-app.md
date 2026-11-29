## Updater and security

- **Mac updates:** the install checks the new bundle's `LSMinimumSystemVersion` against the Mac's macOS and refuses a release the Mac can't run, and keeps the previous bundle (`.<name>.app.old`) until the new version's next start deletes it, instead of deleting it right after the swap, before the new copy had reached the disk or started once.
