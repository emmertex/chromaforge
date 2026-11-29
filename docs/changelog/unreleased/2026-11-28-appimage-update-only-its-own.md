## Updater and security

- **AppImage updates:** which file an AppImage update replaces came from `$APPIMAGE` alone, which every process an AppImage starts inherits. It is now taken only when this program runs from inside the AppImage runtime's mount (`$APPDIR`), as the desktop-entry registration already required; the same applies to the "installed by a package manager" test and to deleting the previous AppImage at the next start.
