## Fixes

- **Library that would not open after a kill:** when the app was killed or crashed while saving the catalog, the library could refuse to open from then on with "Database has been closed". Nothing in it was damaged, and a library already in that state opens again.
