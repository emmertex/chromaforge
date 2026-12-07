## Fixes

- **A damaged catalog is no longer reported as another app's or a newer version's:** a flipped bit in the format or version value of a catalog's store made opening say "made by another app" (create a new catalog) or "needs a newer version" (update the app). Before blaming another app or a newer version, the store's pages are checked on a private copy (a store over 16 GB, or one that can't be copied, keeps the original message); a catalog that fails the check is reported as damaged, with the advice to restore a backup. The catalog itself is not touched.
