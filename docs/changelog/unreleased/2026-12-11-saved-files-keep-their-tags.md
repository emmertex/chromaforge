## Fixes

- **Saved files keep their Finder tags (#1638):** a sidecar save or Update DNG replaces the file with a new one, which now carries over the old file's extended attributes (Finder tags and comments, quarantine, Linux POSIX ACLs) on macOS and Linux, best effort, as it already did its permission bits. Uses `rustix`, already a dependency, rather than a new crate.
