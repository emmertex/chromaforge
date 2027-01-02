## Fixes

- **Replaced files on Windows:** on a ReFS drive, a file that another took the place of while the app was rewriting it is no longer taken for the same one. (#2258)
  - Two files can carry the same file number there, so their lengths are compared first.
