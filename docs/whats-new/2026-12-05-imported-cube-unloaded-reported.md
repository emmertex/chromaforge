### Imported colour profiles
- An imported `.cube` profile whose copy in the library can no longer be loaded (for example a file imported before the reader started refusing a range keyword it cannot honour) stays listed, as before, and now says why: `profiles.menu` and `profiles.list` carry an `unloaded` reason on it, where before the only trace was a line in the log.
