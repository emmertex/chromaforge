## Fixes

- **Quitting from the Dock, at logout or at shutdown (macOS):** these quits end the app through the same questions as ⌘Q instead of cutting off a running import or export without asking, and the exit save (settings, the due backup, closing the library) now runs. Cancel tells the system the app is staying, so a logout or shutdown that asked isn't left waiting.
