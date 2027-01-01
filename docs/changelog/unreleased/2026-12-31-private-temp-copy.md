## Fixes

- **Private files stay private:** the temporary copy made while a file is rewritten can no longer be read by other users of the computer when the file itself cannot. (#2258)
  - macOS and Linux: the copy is private from the start and gets the file's permissions once it is written.
