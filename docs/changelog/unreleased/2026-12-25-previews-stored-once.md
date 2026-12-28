## Library

- **Previews take less space on disk:** a preview picture kept under two names is stored once. (#2295)
  - A preview picture that is kept under two names is now stored once instead of twice (issue #2295).
  - "In use" under Settings > Performance and the size limit of the cache count each stored picture once.
  - On a drive that can't share files, such as an exFAT drive, previews are stored as before.
