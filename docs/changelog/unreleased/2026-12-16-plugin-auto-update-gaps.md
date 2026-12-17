## Fixes

- **Automatic plug-in updates are safer to leave on:** a version you went back from is never installed automatically again (a later one is); a plug-in that is running a command waits for the next pass instead of being updated under it; the pass starts only where the app may do network work by itself, not in headless, `--memory` or no-settings runs; and each automatic install says so with both versions, a **Go Back** button and a line in the plug-in's log.
