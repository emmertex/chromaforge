## Fixes

- **Catalog repair on open:** a catalog stored in the current format was used as loaded: a stack of no photos or one, a stack member that is gone, a photo in two stacks, a collection-folder loop and counters behind the ids in use stayed, which showed as ghost or doubled stack members and "exists" errors. It now gets the same repair as an older snapshot, reported through the open's load report, written by the next save and a no-op for a catalog without damage. A catalog read for Import from Another Catalog is repaired too.
